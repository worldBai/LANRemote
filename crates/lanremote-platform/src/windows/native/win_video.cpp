#include "win_internal.h"

#include <d3d11.h>
#include <d3d11_4.h>
#include <dxgi.h>
#include <dxgi1_2.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mftransform.h>
#include <mferror.h>
#include <codecapi.h>
#include <strmif.h>
#include <mmsystem.h>
#include <wchar.h>
#include <math.h>
#include <new>

// ============================================================================
// Shared Media Foundation reference-counted lifecycle
// ============================================================================

static SRWLOCK g_mf_lock = SRWLOCK_INIT;
static int32_t g_mf_refcount = 0;

static bool lr_mf_acquire(void) {
    AcquireSRWLockExclusive(&g_mf_lock);
    bool ok = true;
    if (g_mf_refcount == 0) {
        HRESULT hr = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
        if (FAILED(hr)) {
            ok = false;
        } else {
            g_mf_refcount = 1;
        }
    } else {
        g_mf_refcount++;
    }
    ReleaseSRWLockExclusive(&g_mf_lock);
    return ok;
}

static void lr_mf_release(void) {
    AcquireSRWLockExclusive(&g_mf_lock);
    if (g_mf_refcount > 0) {
        g_mf_refcount--;
        if (g_mf_refcount == 0) {
            MFShutdown();
        }
    }
    ReleaseSRWLockExclusive(&g_mf_lock);
}

// ============================================================================
// Small utilities
// ============================================================================

static inline uint32_t even_dim(uint32_t v, uint32_t min_v) {
    if (v < min_v) v = min_v;
    if (v > 16384U) v = 16384U;
    v &= ~1U;
    if (v < 2) v = 2;
    return v;
}

static inline uint32_t clamp_bitrate_kbps(uint32_t v) {
    if (v == 0) return 8000;
    if (v > 500000U) return 500000U;
    return v;
}

static inline uint32_t clamp_fps(uint32_t v) {
    if (v == 0) return 60;
    if (v > 240U) return 240U;
    return v;
}

static inline bool is_bgra8_format(DXGI_FORMAT fmt) {
    return fmt == DXGI_FORMAT_B8G8R8A8_UNORM || fmt == DXGI_FORMAT_B8G8R8A8_UNORM_SRGB;
}

static bool lr_win_video_stats_enabled(void) {
    static volatile LONG state = 0; // 0=uninit, 1=off, 2=on
    LONG cur = InterlockedCompareExchange(&state, 0, 0);
    if (cur != 0) return cur == 2;
    char buf[16] = {};
    DWORD n = GetEnvironmentVariableA("LANREMOTE_VIDEO_STATS", buf, sizeof(buf));
    bool on = (n > 0 && buf[0] != '0');
    InterlockedExchange(&state, on ? 2 : 1);
    return on;
}

static volatile LONG g_lr_win_out_pkts = 0;

static uint32_t preset_to_quality_vs_speed(int32_t preset) {
    switch (preset) {
        case 0: return 0;  // P1: ultra low latency
        case 1: return 30; // P2: performance
        case 2: return 65; // P4: balanced
        case 3: return 95; // P6: quality
        default: return 0;
    }
}

static bool has_annexb_keyframe(const uint8_t *data, size_t len, bool is_hevc) {
    if (!data || len < 5) return false;
    size_t i = 0;
    while (i + 4 < len) {
        size_t sc = 0;
        if (data[i] == 0 && data[i + 1] == 0) {
            if (data[i + 2] == 1) sc = 3;
            else if (i + 4 < len && data[i + 2] == 0 && data[i + 3] == 1) sc = 4;
        }
        if (sc > 0 && i + sc < len) {
            uint8_t h = data[i + sc];
            if (is_hevc) {
                uint8_t ntype = (h >> 1) & 0x3F;
                if (ntype >= 16 && ntype <= 21) return true; // BLA/IDR/CRA
            } else {
                uint8_t ntype = h & 0x1F;
                if (ntype == 5 || ntype == 7) return true; // IDR / SPS
            }
            i += sc + 1;
        } else {
            i++;
        }
    }
    return false;
}

static void bgra_to_nv12_cpu(
    const uint8_t *src_bgra,
    uint32_t src_w,
    uint32_t src_h,
    uint32_t src_stride,
    uint8_t *dst_y,
    uint32_t dst_y_stride,
    uint8_t *dst_uv,
    uint32_t dst_uv_stride,
    uint32_t dst_w,
    uint32_t dst_h
) {
    if (!src_bgra || !dst_y || !dst_uv || src_w == 0 || src_h == 0 || dst_w < 2 || dst_h < 2) {
        return;
    }
    for (uint32_t y = 0; y < dst_h; y++) {
        uint32_t sy = (uint32_t)((uint64_t)y * src_h / dst_h);
        if (sy >= src_h) sy = src_h - 1;
        const uint8_t *srow = src_bgra + (size_t)sy * src_stride;
        uint8_t *yrow = dst_y + (size_t)y * dst_y_stride;
        bool write_uv = ((y & 1) == 0);
        uint8_t *uvrow = write_uv ? (dst_uv + (size_t)(y >> 1) * dst_uv_stride) : nullptr;

        for (uint32_t x = 0; x < dst_w; x++) {
            uint32_t sx = (uint32_t)((uint64_t)x * src_w / dst_w);
            if (sx >= src_w) sx = src_w - 1;
            const uint8_t *px = srow + (size_t)sx * 4;
            int32_t b = px[0];
            int32_t g = px[1];
            int32_t r = px[2];
            // BT.709 video range
            int32_t yy = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
            yrow[x] = (uint8_t)(yy < 16 ? 16 : (yy > 235 ? 235 : yy));

            if (write_uv && ((x & 1) == 0)) {
                int32_t u = ((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128;
                int32_t v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
                uvrow[x] = (uint8_t)(u < 16 ? 16 : (u > 240 ? 240 : u));
                uvrow[x + 1] = (uint8_t)(v < 16 ? 16 : (v > 240 ? 240 : v));
            }
        }
    }
}

static void classify_mft_vendor(IMFActivate *act, bool *is_hw, int32_t *vendor_id, char friendly[96]) {
    *is_hw = false;
    *vendor_id = 0;
    lr_win_copy_utf8(friendly, 96, "");

    wchar_t wbuf[128] = {};
    UINT32 len = 0;
    if (SUCCEEDED(act->GetString(MFT_FRIENDLY_NAME_Attribute, wbuf, 128, &len))) {
        lr_win_utf16_to_utf8(wbuf, friendly, 96);
    }

    wbuf[0] = L'\0';
    if (SUCCEEDED(act->GetString(MFT_ENUM_HARDWARE_VENDOR_ID_Attribute, wbuf, 128, &len)) && wbuf[0]) {
        *is_hw = true;
        if (wcsstr(wbuf, L"10DE") || wcsstr(wbuf, L"10de")) *vendor_id = 0x10DE;
        else if (wcsstr(wbuf, L"8086")) *vendor_id = 0x8086;
        else if (wcsstr(wbuf, L"1002")) *vendor_id = 0x1002;
    }

    UINT32 hw_url_len = 0;
    if (!*is_hw && SUCCEEDED(act->GetStringLength(MFT_ENUM_HARDWARE_URL_Attribute, &hw_url_len)) && hw_url_len > 0) {
        *is_hw = true;
    }
    if (*vendor_id == 0 && friendly[0]) {
        if (strstr(friendly, "NVIDIA") || strstr(friendly, "NVENC") || strstr(friendly, "NVDEC")) {
            *vendor_id = 0x10DE;
            *is_hw = true;
        } else if (strstr(friendly, "Intel") || strstr(friendly, "QuickSync") || strstr(friendly, "QSV")) {
            *vendor_id = 0x8086;
            *is_hw = true;
        } else if (strstr(friendly, "AMD") || strstr(friendly, "AMF") || strstr(friendly, "Radeon")) {
            *vendor_id = 0x1002;
            *is_hw = true;
        }
    }
}

static int score_mft_candidate(bool is_hw, int32_t vendor_id, int32_t gpu_pref, int32_t capture_vendor_id) {
    if (gpu_pref == 3) {
        return is_hw ? -1000 : 100;
    }
    if (!is_hw) return 10;
    // Prefer the MFT belonging to the capture adapter so D3D11 surfaces stay zero-copy
    // and we avoid loading a foreign GPU's MFT onto a mismatched IMFDXGIDeviceManager.
    int match_bonus = (capture_vendor_id != 0 && vendor_id == capture_vendor_id && gpu_pref != 1) ? 100 : 0;
    if (gpu_pref == 1) {
        // PreferDiscrete: NVIDIA -> AMD -> Intel -> other HW (ignore capture vendor so dGPU wins).
        if (vendor_id == 0x10DE) return 100;
        if (vendor_id == 0x1002) return 85;
        if (vendor_id == 0x8086) return 70;
        return 60;
    }
    // PreferIntegrated (0) / Auto (2): capture adapter match first, then Intel -> AMD -> NVIDIA
    if (vendor_id == 0x8086) return 100 + match_bonus;
    if (vendor_id == 0x1002) return 85 + match_bonus;
    if (vendor_id == 0x10DE) return 75 + match_bonus;
    return 65;
}

static const char *codec_label(
    bool is_hw,
    int32_t vendor_id,
    bool is_hevc,
    bool is_encoder
) {
    if (!is_hw) {
        return is_hevc ? "MF SW H.265" : "MF SW H.264";
    }
    if (vendor_id == 0x10DE) {
        if (is_encoder) return is_hevc ? "dGPU NVENC H.265" : "dGPU NVENC H.264";
        return is_hevc ? "dGPU NVDEC H.265" : "dGPU NVDEC H.264";
    }
    if (vendor_id == 0x8086) {
        return is_hevc ? "iGPU QSV H.265" : "iGPU QSV H.264";
    }
    if (vendor_id == 0x1002) {
        if (is_encoder) return is_hevc ? "dGPU AMF H.265" : "dGPU AMF H.264";
        return is_hevc ? "dGPU VCN H.265" : "dGPU VCN H.264";
    }
    return is_hevc ? "MF HW H.265" : "MF HW H.264";
}

struct MftCand {
    UINT32 idx;
    bool is_hw;
    int32_t vendor_id;
    int score;
};

static UINT32 sort_mft_candidates(
    IMFActivate **acts,
    UINT32 count,
    int32_t gpu_pref,
    int32_t capture_vendor_id,
    MftCand out[32]
) {
    UINT32 nc = count < 32 ? count : 32;
    for (UINT32 i = 0; i < nc; i++) {
        char friendly[96];
        out[i].idx = i;
        classify_mft_vendor(acts[i], &out[i].is_hw, &out[i].vendor_id, friendly);
        out[i].score = score_mft_candidate(out[i].is_hw, out[i].vendor_id, gpu_pref, capture_vendor_id);
    }
    for (UINT32 i = 1; i < nc; i++) {
        MftCand key = out[i];
        int j = (int)i - 1;
        while (j >= 0 && out[j].score < key.score) {
            out[j + 1] = out[j];
            j--;
        }
        out[j + 1] = key;
    }
    return nc;
}

static void shutdown_and_release_mft(IMFTransform *&mft) {
    if (!mft) return;
    IMFShutdown *sd = nullptr;
    if (SUCCEEDED(mft->QueryInterface(__uuidof(IMFShutdown), (void **)&sd)) && sd) {
        (void)sd->Shutdown();
        SafeRelease(sd);
    }
    SafeRelease(mft);
}

static HRESULT set_codec_api_u32_hr(ICodecAPI *api, const GUID &guid, uint32_t val) {
    if (!api) return E_POINTER;
    VARIANT v = {};
    v.vt = VT_UI4;
    v.ulVal = val;
    return api->SetValue(&guid, &v);
}

static void set_codec_api_u32(ICodecAPI *api, const GUID &guid, uint32_t val) {
    (void)set_codec_api_u32_hr(api, guid, val);
}

static void set_codec_api_bool(ICodecAPI *api, const GUID &guid, bool val) {
    if (!api) return;
    VARIANT v = {};
    v.vt = VT_BOOL;
    v.boolVal = val ? VARIANT_TRUE : VARIANT_FALSE;
    (void)api->SetValue(&guid, &v);
}

static bool unlock_if_async_mft(IMFTransform *mft, bool *is_async_out, IMFMediaEventGenerator **evt_gen_out) {
    *is_async_out = false;
    *evt_gen_out = nullptr;
    IMFAttributes *attrs = nullptr;
    if (SUCCEEDED(mft->GetAttributes(&attrs)) && attrs) {
        UINT32 is_async = 0;
        if (SUCCEEDED(attrs->GetUINT32(MF_TRANSFORM_ASYNC, &is_async)) && is_async) {
            if (FAILED(attrs->SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK, TRUE))) {
                SafeRelease(attrs);
                return false;
            }
            *is_async_out = true;
            if (FAILED(mft->QueryInterface(__uuidof(IMFMediaEventGenerator), (void **)evt_gen_out)) || !*evt_gen_out) {
                SafeRelease(attrs);
                return false;
            }
        }
        SafeRelease(attrs);
    }
    return true;
}

static bool create_d3d11_device_for_adapter(
    IDXGIAdapter *adapter,
    ID3D11Device **dev_out,
    ID3D11DeviceContext **ctx_out
) {
    D3D_FEATURE_LEVEL levels[] = {
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    };
    UINT flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
    D3D_DRIVER_TYPE drv_type = adapter ? D3D_DRIVER_TYPE_UNKNOWN : D3D_DRIVER_TYPE_HARDWARE;
    HRESULT hr = D3D11CreateDevice(
        adapter,
        drv_type,
        nullptr,
        flags,
        levels,
        4,
        D3D11_SDK_VERSION,
        dev_out,
        nullptr,
        ctx_out
    );
    if (FAILED(hr)) {
        // Retry without VIDEO_SUPPORT if adapter only supports basic D3D11.
        flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        hr = D3D11CreateDevice(
            adapter,
            drv_type,
            nullptr,
            flags,
            levels,
            4,
            D3D11_SDK_VERSION,
            dev_out,
            nullptr,
            ctx_out
        );
    }
    if (SUCCEEDED(hr) && *dev_out) {
        ID3D11Multithread *mt = nullptr;
        if (SUCCEEDED((*dev_out)->QueryInterface(__uuidof(ID3D11Multithread), (void **)&mt)) && mt) {
            mt->SetMultithreadProtected(TRUE);
            SafeRelease(mt);
        }
        return true;
    }
    return false;
}

static bool find_dxgi_output_for_display(
    uint32_t display_id,
    IDXGIAdapter1 **adapter_out,
    IDXGIOutput1 **output1_out,
    RECT *rect_out
) {
    *adapter_out = nullptr;
    *output1_out = nullptr;
    wchar_t target_dev[32] = {};
    RECT target_rect = {};
    if (!lr_win_get_display_device_name(display_id, target_dev, &target_rect, nullptr)) {
        return false;
    }

    IDXGIFactory1 *factory = nullptr;
    if (FAILED(CreateDXGIFactory1(__uuidof(IDXGIFactory1), (void **)&factory)) || !factory) {
        return false;
    }

    bool found = false;
    for (UINT ai = 0; !found; ai++) {
        IDXGIAdapter1 *adapter = nullptr;
        if (factory->EnumAdapters1(ai, &adapter) == DXGI_ERROR_NOT_FOUND) break;
        if (!adapter) continue;

        for (UINT oi = 0; !found; oi++) {
            IDXGIOutput *out = nullptr;
            if (adapter->EnumOutputs(oi, &out) == DXGI_ERROR_NOT_FOUND) break;
            if (!out) continue;

            DXGI_OUTPUT_DESC od = {};
            if (SUCCEEDED(out->GetDesc(&od)) && _wcsicmp(od.DeviceName, target_dev) == 0) {
                IDXGIOutput1 *out1 = nullptr;
                if (SUCCEEDED(out->QueryInterface(__uuidof(IDXGIOutput1), (void **)&out1)) && out1) {
                    adapter->AddRef();
                    *adapter_out = adapter;
                    *output1_out = out1;
                    if (rect_out) *rect_out = od.DesktopCoordinates;
                    found = true;
                }
            }
            SafeRelease(out);
        }
        SafeRelease(adapter);
    }

    // Fallback to first output if exact device match failed.
    if (!found) {
        IDXGIAdapter1 *adapter = nullptr;
        if (SUCCEEDED(factory->EnumAdapters1(0, &adapter)) && adapter) {
            IDXGIOutput *out = nullptr;
            if (SUCCEEDED(adapter->EnumOutputs(0, &out)) && out) {
                DXGI_OUTPUT_DESC od = {};
                out->GetDesc(&od);
                IDXGIOutput1 *out1 = nullptr;
                if (SUCCEEDED(out->QueryInterface(__uuidof(IDXGIOutput1), (void **)&out1)) && out1) {
                    *adapter_out = adapter;
                    adapter->AddRef();
                    *output1_out = out1;
                    if (rect_out) *rect_out = od.DesktopCoordinates;
                    found = true;
                }
                SafeRelease(out);
            }
            SafeRelease(adapter);
        }
    }

    SafeRelease(factory);
    return found;
}

static bool select_preferred_adapter(int32_t gpu_pref, IDXGIAdapter1 **adapter_out) {
    *adapter_out = nullptr;
    if (gpu_pref == 3) return false;

    IDXGIFactory1 *factory = nullptr;
    if (FAILED(CreateDXGIFactory1(__uuidof(IDXGIFactory1), (void **)&factory)) || !factory) {
        return false;
    }

    IDXGIAdapter1 *best = nullptr;
    int best_score = -1000;
    const uint64_t MB512 = 512ULL * 1024ULL * 1024ULL;

    for (UINT i = 0; ; i++) {
        IDXGIAdapter1 *ad = nullptr;
        if (factory->EnumAdapters1(i, &ad) == DXGI_ERROR_NOT_FOUND) break;
        if (!ad) continue;
        DXGI_ADAPTER_DESC1 desc = {};
        if (SUCCEEDED(ad->GetDesc1(&desc))) {
            bool is_sw = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) != 0 ||
                         (desc.VendorId == 0x1414 && desc.DeviceId == 0x008C);
            if (!is_sw) {
                bool is_igpu = (desc.VendorId == 0x8086 && desc.DedicatedVideoMemory < MB512) ||
                               (desc.VendorId == 0x1002 && desc.DedicatedVideoMemory < MB512);
                int score = 10;
                if (gpu_pref == 1) {
                    if (desc.VendorId == 0x10DE) score = 100;
                    else if (!is_igpu) score = 80;
                    else score = 40;
                } else {
                    if (is_igpu) score = 100;
                    else if (desc.VendorId == 0x1002) score = 70;
                    else if (desc.VendorId == 0x10DE) score = 60;
                }
                if (score > best_score) {
                    SafeRelease(best);
                    best = ad;
                    best->AddRef();
                    best_score = score;
                }
            }
        }
        SafeRelease(ad);
    }

    SafeRelease(factory);
    *adapter_out = best;
    return best != nullptr;
}

// ============================================================================
// Video Capture & Media Foundation Encode Session
// ============================================================================

struct LRWinCaptureSession {
    LRWinEncodedPacketCb cb;
    void *ctx;

    SRWLOCK cfg_lock;
    volatile LONG running;
    volatile LONG dirty_cfg;
    volatile LONG force_kf;
    volatile LONG show_cursor;
    uint32_t display_id;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t bitrate_kbps;
    int32_t gpu_pref;
    bool is_hevc;
    volatile LONG active_codec;
    const char *volatile encoder_name;

    HANDLE ready_event;
    HANDLE stop_event;
    HANDLE thread;
};

struct WinMfEventRelay : public IMFAsyncCallback {
    volatile LONG ref_count;
    volatile LONG cancelled;
    SRWLOCK lock;
    IMFAsyncResult *pending_result;
    HANDLE wake_event;
    HANDLE idle_event;

    WinMfEventRelay()
        : ref_count(1),
          cancelled(0),
          pending_result(nullptr),
          wake_event(CreateEventW(nullptr, FALSE, FALSE, nullptr)),
          idle_event(CreateEventW(nullptr, TRUE, TRUE, nullptr)) {
        InitializeSRWLock(&lock);
    }

    ~WinMfEventRelay() {
        IMFAsyncResult *res = take_pending();
        SafeRelease(res);
        if (wake_event) CloseHandle(wake_event);
        if (idle_event) CloseHandle(idle_event);
    }

    bool valid() const {
        return wake_event != nullptr && idle_event != nullptr;
    }

    IMFAsyncResult *take_pending() {
        AcquireSRWLockExclusive(&lock);
        IMFAsyncResult *res = pending_result;
        pending_result = nullptr;
        ReleaseSRWLockExclusive(&lock);
        return res;
    }

    STDMETHODIMP QueryInterface(REFIID riid, void **ppv) override {
        if (!ppv) return E_POINTER;
        if (riid == __uuidof(IUnknown) || riid == __uuidof(IMFAsyncCallback)) {
            *ppv = static_cast<IMFAsyncCallback *>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }

    STDMETHODIMP_(ULONG) AddRef() override {
        return (ULONG)InterlockedIncrement(&ref_count);
    }

    STDMETHODIMP_(ULONG) Release() override {
        LONG r = InterlockedDecrement(&ref_count);
        if (r == 0) {
            delete this;
        }
        return (ULONG)r;
    }

    STDMETHODIMP GetParameters(DWORD *flags, DWORD *queue) override {
        if (flags) *flags = MFASYNC_FAST_IO_PROCESSING_CALLBACK;
        if (queue) *queue = MFASYNC_CALLBACK_QUEUE_MULTITHREADED;
        return S_OK;
    }

    STDMETHODIMP Invoke(IMFAsyncResult *pResult) override {
        // Never touch IMFTransform or IMFMediaEventGenerator from the RTWorkQ thread;
        // hand the async result back to capture_thread_fn for single-threaded draining.
        if (InterlockedCompareExchange(&cancelled, 0, 0) == 0 && pResult) {
            pResult->AddRef();
            AcquireSRWLockExclusive(&lock);
            IMFAsyncResult *old = pending_result;
            pending_result = pResult;
            ReleaseSRWLockExclusive(&lock);
            SafeRelease(old);
            if (wake_event) SetEvent(wake_event);
        }
        if (idle_event) SetEvent(idle_event);
        return S_OK;
    }
};

struct WinMfEncoder {
    IMFTransform *mft;
    IMFMediaEventGenerator *evt_gen;
    WinMfEventRelay *evt_relay;
    ICodecAPI *codec_api;
    IMFDXGIDeviceManager *dxgi_mgr;
    UINT dxgi_reset_token;
    bool is_async;
    bool evt_armed;
    bool uses_d3d;
    bool is_hevc;
    bool stream_started;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t need_input_credits;
    uint64_t in_flight_ts[4];
    uint32_t in_flight_len;
    const char *name;
};

static void mf_encoder_prune_in_flight(WinMfEncoder *enc, uint64_t now_us) {
    if (!enc) return;
    uint32_t drop = 0;
    while (drop < enc->in_flight_len &&
           now_us >= enc->in_flight_ts[drop] &&
           (now_us - enc->in_flight_ts[drop]) >= 50000ULL) {
        drop++;
    }
    if (drop > 0) {
        for (uint32_t i = drop; i < enc->in_flight_len; i++) {
            enc->in_flight_ts[i - drop] = enc->in_flight_ts[i];
        }
        enc->in_flight_len -= drop;
    }
}

static void mf_encoder_pop_in_flight(WinMfEncoder *enc) {
    if (!enc || enc->in_flight_len == 0) return;
    for (uint32_t i = 1; i < enc->in_flight_len; i++) {
        enc->in_flight_ts[i - 1] = enc->in_flight_ts[i];
    }
    enc->in_flight_len--;
}

static void mf_encoder_push_in_flight(WinMfEncoder *enc, uint64_t now_us) {
    if (!enc) return;
    if (enc->in_flight_len < 4) {
        enc->in_flight_ts[enc->in_flight_len++] = now_us;
    } else {
        for (uint32_t i = 1; i < 4; i++) {
            enc->in_flight_ts[i - 1] = enc->in_flight_ts[i];
        }
        enc->in_flight_ts[3] = now_us;
    }
}

static uint32_t mf_encoder_peak_bps(uint32_t bitrate_kbps, int32_t preset) {
    // Scale VBR peak headroom across all GPU vendors: 1.25x / 1.50x / 1.75x / 2.00x.
    uint64_t num = 5ULL;
    switch (preset) {
        case 1: num = 6ULL; break;
        case 2: num = 7ULL; break;
        case 3: num = 8ULL; break;
        default: num = 5ULL; break;
    }
    uint64_t peak_kbps = ((uint64_t)bitrate_kbps * num) / 4ULL;
    if (peak_kbps > 150000ULL) peak_kbps = 150000ULL;
    if (peak_kbps < (uint64_t)bitrate_kbps) peak_kbps = (uint64_t)bitrate_kbps;
    return (uint32_t)(peak_kbps * 1000ULL);
}

static void mf_encoder_apply_rate_control(
    ICodecAPI *codec_api,
    uint32_t fps,
    uint32_t bitrate_kbps,
    bool is_hevc
) {
    if (!codec_api) return;
    uint32_t safe_fps = clamp_fps(fps);
    int32_t preset = lr_win_nvenc_get_preset();
    uint32_t avg_bps = bitrate_kbps * 1000U;
    uint32_t max_bps = mf_encoder_peak_bps(bitrate_kbps, preset);

    set_codec_api_bool(codec_api, CODECAPI_AVLowLatencyMode, true);
    set_codec_api_u32(codec_api, CODECAPI_AVEncMPVDefaultBPictureCount, 0);
    // Prefer PeakConstrainedVBR to save LAN bandwidth on static desktops; fall back to CBR.
    HRESULT rc_hr = set_codec_api_u32_hr(
        codec_api,
        CODECAPI_AVEncCommonRateControlMode,
        eAVEncCommonRateControlMode_PeakConstrainedVBR
    );
    if (SUCCEEDED(rc_hr)) {
        set_codec_api_u32(codec_api, CODECAPI_AVEncCommonMeanBitRate, avg_bps);
        set_codec_api_u32(codec_api, CODECAPI_AVEncCommonMaxBitRate, max_bps);
    } else {
        set_codec_api_u32(codec_api, CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_CBR);
        set_codec_api_u32(codec_api, CODECAPI_AVEncCommonMeanBitRate, avg_bps);
    }
    set_codec_api_u32(codec_api, CODECAPI_AVEncMPVGOPSize, safe_fps * 4U);
    set_codec_api_u32(codec_api, CODECAPI_AVEncCommonQualityVsSpeed, preset_to_quality_vs_speed(preset));
    if (!is_hevc) {
        set_codec_api_bool(codec_api, CODECAPI_AVEncH264CABACEnable, true);
    }
}

static void mf_encoder_update_bitrate_runtime(
    ICodecAPI *codec_api,
    uint32_t fps,
    uint32_t bitrate_kbps
) {
    if (!codec_api) return;
    uint32_t safe_fps = clamp_fps(fps);
    int32_t preset = lr_win_nvenc_get_preset();
    uint32_t avg_bps = bitrate_kbps * 1000U;
    uint32_t max_bps = mf_encoder_peak_bps(bitrate_kbps, preset);
    set_codec_api_u32(codec_api, CODECAPI_AVEncCommonMaxBitRate, max_bps);
    set_codec_api_u32(codec_api, CODECAPI_AVEncCommonMeanBitRate, avg_bps);
    // Re-apply MaxBitRate after MeanBitRate so decreasing bitrate keeps Mean <= Max on strict MFTs.
    set_codec_api_u32(codec_api, CODECAPI_AVEncCommonMaxBitRate, max_bps);
    set_codec_api_u32(codec_api, CODECAPI_AVEncMPVGOPSize, safe_fps * 4U);
    set_codec_api_u32(codec_api, CODECAPI_AVEncCommonQualityVsSpeed, preset_to_quality_vs_speed(preset));
}

static bool mf_encoder_arm_event(WinMfEncoder *enc) {
    if (!enc || !enc->is_async || !enc->evt_gen || !enc->evt_relay) return true;
    if (enc->evt_armed) return true;
    ResetEvent(enc->evt_relay->idle_event);
    HRESULT hr = enc->evt_gen->BeginGetEvent(enc->evt_relay, nullptr);
    if (FAILED(hr)) {
        SetEvent(enc->evt_relay->idle_event);
        return false;
    }
    enc->evt_armed = true;
    return true;
}

static void mf_encoder_destroy(WinMfEncoder *enc) {
    if (!enc) return;
    if (enc->evt_relay) {
        InterlockedExchange(&enc->evt_relay->cancelled, 1);
        IMFAsyncResult *pending = enc->evt_relay->take_pending();
        if (pending) {
            if (enc->evt_gen) {
                IMFMediaEvent *evt = nullptr;
                if (SUCCEEDED(enc->evt_gen->EndGetEvent(pending, &evt))) {
                    SafeRelease(evt);
                }
            }
            SafeRelease(pending);
            enc->evt_armed = false;
        }
    }
    if (enc->mft) {
        // Flush and drain pending async RTWorkQ events before teardown; NVIDIA's
        // nvEncMFTH264x.dll can dereference freed internal state if Shutdown races
        // an in-flight worker callback.
        if (enc->stream_started) {
            enc->mft->ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            enc->mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            enc->mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
        if (enc->uses_d3d) {
            enc->mft->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
        }
        IMFShutdown *sd = nullptr;
        if (SUCCEEDED(enc->mft->QueryInterface(__uuidof(IMFShutdown), (void **)&sd)) && sd) {
            (void)sd->Shutdown();
            SafeRelease(sd);
        }
        if (enc->evt_relay && enc->evt_relay->idle_event) {
            WaitForSingleObject(enc->evt_relay->idle_event, 200);
            IMFAsyncResult *late = enc->evt_relay->take_pending();
            SafeRelease(late);
        }
        if (enc->is_async) {
            Sleep(25);
        }
        SafeRelease(enc->evt_relay);
        SafeRelease(enc->evt_gen);
        SafeRelease(enc->codec_api);
        SafeRelease(enc->mft);
    } else {
        SafeRelease(enc->evt_relay);
        SafeRelease(enc->evt_gen);
        SafeRelease(enc->codec_api);
    }
    SafeRelease(enc->dxgi_mgr);
    memset(enc, 0, sizeof(*enc));
}

static bool mf_encoder_open_one(
    WinMfEncoder *enc,
    IMFActivate *act,
    ID3D11Device *d3d_dev,
    int32_t capture_vendor_id,
    uint32_t w,
    uint32_t h,
    uint32_t fps,
    uint32_t bitrate_kbps,
    bool is_hevc,
    bool is_hw,
    int32_t vendor_id
) {
    memset(enc, 0, sizeof(*enc));
    IMFTransform *mft = nullptr;
    if (FAILED(act->ActivateObject(__uuidof(IMFTransform), (void **)&mft)) || !mft) {
        return false;
    }

    bool is_async = false;
    IMFMediaEventGenerator *evt_gen = nullptr;
    if (!unlock_if_async_mft(mft, &is_async, &evt_gen)) {
        // Release MFT and let IMFActivate::ShutdownObject perform single shutdown.
        SafeRelease(mft);
        act->ShutdownObject();
        return false;
    }

    IMFDXGIDeviceManager *dxgi_mgr = nullptr;
    UINT reset_token = 0;
    bool uses_d3d = false;
    bool vendor_matches_capture = (vendor_id == 0 || capture_vendor_id == 0 || vendor_id == capture_vendor_id);
    if (is_hw && d3d_dev && vendor_matches_capture) {
        if (SUCCEEDED(MFCreateDXGIDeviceManager(&reset_token, &dxgi_mgr)) && dxgi_mgr) {
            if (SUCCEEDED(dxgi_mgr->ResetDevice(d3d_dev, reset_token))) {
                HRESULT d3d_hr = mft->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, (ULONG_PTR)dxgi_mgr);
                if (lr_win_video_stats_enabled()) {
                    fprintf(stderr, "[lr-win-vid] SET_D3D_MANAGER hr=0x%08lx vendor=0x%x cap_vendor=0x%x\n",
                            (unsigned long)d3d_hr, vendor_id, capture_vendor_id);
                    fflush(stderr);
                }
                if (SUCCEEDED(d3d_hr)) {
                    uses_d3d = true;
                }
            }
        }
        if (!uses_d3d) {
            SafeRelease(dxgi_mgr);
        }
    }

    IMFAttributes *mft_attrs = nullptr;
    if (SUCCEEDED(mft->GetAttributes(&mft_attrs)) && mft_attrs) {
        mft_attrs->SetUINT32(MF_LOW_LATENCY, TRUE);
        SafeRelease(mft_attrs);
    }

    ICodecAPI *codec_api = nullptr;
    if (SUCCEEDED(mft->QueryInterface(__uuidof(ICodecAPI), (void **)&codec_api)) && codec_api) {
        mf_encoder_apply_rate_control(codec_api, fps, bitrate_kbps, is_hevc);
    }

    IMFMediaType *out_type = nullptr;
    bool ok = false;
    if (SUCCEEDED(MFCreateMediaType(&out_type)) && out_type) {
        out_type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
        out_type->SetGUID(MF_MT_SUBTYPE, is_hevc ? MFVideoFormat_HEVC : MFVideoFormat_H264);
        out_type->SetUINT32(MF_MT_AVG_BITRATE, bitrate_kbps * 1000U);
        MFSetAttributeSize(out_type, MF_MT_FRAME_SIZE, w, h);
        MFSetAttributeRatio(out_type, MF_MT_FRAME_RATE, fps, 1);
        MFSetAttributeRatio(out_type, MF_MT_PIXEL_ASPECT_RATIO, 1, 1);
        out_type->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive);
        out_type->SetUINT32(MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709);
        out_type->SetUINT32(MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235);
        out_type->SetUINT32(MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709);
        out_type->SetUINT32(MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709);

        HRESULT set_out_hr = E_FAIL;
        if (!is_hevc) {
            out_type->SetUINT32(MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High);
            set_out_hr = mft->SetOutputType(0, out_type, 0);
            if (FAILED(set_out_hr)) {
                out_type->SetUINT32(MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main);
                set_out_hr = mft->SetOutputType(0, out_type, 0);
            }
        } else {
            set_out_hr = mft->SetOutputType(0, out_type, 0);
        }

        if (SUCCEEDED(set_out_hr)) {
            IMFMediaType *in_type = nullptr;
            if (SUCCEEDED(MFCreateMediaType(&in_type)) && in_type) {
                in_type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
                in_type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_NV12);
                MFSetAttributeSize(in_type, MF_MT_FRAME_SIZE, w, h);
                MFSetAttributeRatio(in_type, MF_MT_FRAME_RATE, fps, 1);
                MFSetAttributeRatio(in_type, MF_MT_PIXEL_ASPECT_RATIO, 1, 1);
                in_type->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive);
                in_type->SetUINT32(MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709);
                in_type->SetUINT32(MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235);
                in_type->SetUINT32(MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709);
                in_type->SetUINT32(MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709);

                if (SUCCEEDED(mft->SetInputType(0, in_type, 0))) {
                    ok = true;
                }
                SafeRelease(in_type);
            }
        }
        SafeRelease(out_type);
    }

    if (!ok) {
        SafeRelease(evt_gen);
        SafeRelease(codec_api);
        SafeRelease(dxgi_mgr);
        SafeRelease(mft);
        act->ShutdownObject();
        return false;
    }

    // Re-apply low-latency/GOP/rate-control after media type negotiation in case the MFT resets them.
    if (codec_api) {
        mf_encoder_apply_rate_control(codec_api, fps, bitrate_kbps, is_hevc);
    }

    WinMfEventRelay *evt_relay = nullptr;
    if (is_async && evt_gen) {
        evt_relay = new (std::nothrow) WinMfEventRelay();
        if (!evt_relay || !evt_relay->valid()) {
            SafeRelease(evt_relay);
            SafeRelease(evt_gen);
            SafeRelease(codec_api);
            SafeRelease(dxgi_mgr);
            SafeRelease(mft);
            act->ShutdownObject();
            return false;
        }
    }

    mft->ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
    mft->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
    mft->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

    enc->mft = mft;
    enc->evt_gen = evt_gen;
    enc->evt_relay = evt_relay;
    enc->codec_api = codec_api;
    enc->dxgi_mgr = dxgi_mgr;
    enc->dxgi_reset_token = reset_token;
    enc->is_async = is_async;
    enc->evt_armed = false;
    enc->uses_d3d = uses_d3d;
    enc->is_hevc = is_hevc;
    enc->stream_started = true;
    enc->width = w;
    enc->height = h;
    enc->fps = fps;
    enc->need_input_credits = is_async ? 0 : 1;
    enc->in_flight_len = 0;
    enc->name = codec_label(is_hw, vendor_id, is_hevc, true);
    if (lr_win_video_stats_enabled()) {
        fprintf(stderr, "[lr-win-vid] enc_open ok name=%s is_async=%d uses_d3d=%d %ux%u@%u br=%u\n",
                enc->name, (int)enc->is_async, (int)enc->uses_d3d, w, h, fps, bitrate_kbps);
        fflush(stderr);
    }
    if (enc->is_async && enc->evt_relay) {
        (void)mf_encoder_arm_event(enc);
    }
    return true;
}

static bool mf_encoder_open(
    WinMfEncoder *enc,
    ID3D11Device *d3d_dev,
    int32_t capture_vendor_id,
    uint32_t w,
    uint32_t h,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool is_hevc
) {
    MFT_REGISTER_TYPE_INFO out_info = {};
    out_info.guidMajorType = MFMediaType_Video;
    out_info.guidSubtype = is_hevc ? MFVideoFormat_HEVC : MFVideoFormat_H264;

    UINT32 flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
    if (gpu_pref != 3) {
        flags |= MFT_ENUM_FLAG_HARDWARE;
    }

    IMFActivate **acts = nullptr;
    UINT32 count = 0;
    if (FAILED(MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, nullptr, &out_info, &acts, &count)) || count == 0) {
        return false;
    }

    MftCand cands[32] = {};
    UINT32 nc = sort_mft_candidates(acts, count, gpu_pref, capture_vendor_id, cands);

    bool ok = false;
    bool try_foreign_second_pass = (capture_vendor_id != 0 && gpu_pref != 1);
    for (int pass = 0; pass < (try_foreign_second_pass ? 2 : 1) && !ok; pass++) {
        for (UINT32 i = 0; i < nc; i++) {
            if (cands[i].score < 0) continue;
            bool is_foreign_hw = (cands[i].is_hw && capture_vendor_id != 0 &&
                                  cands[i].vendor_id != 0 && cands[i].vendor_id != capture_vendor_id);
            if (try_foreign_second_pass &&
                ((pass == 0 && (!cands[i].is_hw || is_foreign_hw)) ||
                 (pass == 1 && (cands[i].is_hw && !is_foreign_hw)))) {
                continue;
            }
            if (mf_encoder_open_one(
                    enc,
                    acts[cands[i].idx],
                    d3d_dev,
                    capture_vendor_id,
                    w,
                    h,
                    fps,
                    bitrate_kbps,
                    is_hevc,
                    cands[i].is_hw,
                    cands[i].vendor_id)) {
                ok = true;
                break;
            }
        }
    }

    for (UINT32 i = 0; i < count; i++) {
        SafeRelease(acts[i]);
    }
    CoTaskMemFree(acts);
    return ok;
}

static HRESULT mf_encoder_try_drain_output(
    WinMfEncoder *enc,
    LRWinEncodedPacketCb cb,
    void *ctx
) {
    MFT_OUTPUT_STREAM_INFO info = {};
    HRESULT ihr = enc->mft->GetOutputStreamInfo(0, &info);
    if (FAILED(ihr)) return ihr;

    IMFSample *out_sample = nullptr;
    IMFMediaBuffer *out_buf = nullptr;
    bool mft_provides = (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES) != 0;
    if (!mft_provides) {
        if (FAILED(MFCreateSample(&out_sample)) || !out_sample) return E_OUTOFMEMORY;
        DWORD sz = info.cbSize > 0 ? info.cbSize : (enc->width * enc->height);
        if (FAILED(MFCreateMemoryBuffer(sz, &out_buf)) || !out_buf) {
            SafeRelease(out_sample);
            return E_OUTOFMEMORY;
        }
        out_sample->AddBuffer(out_buf);
    }

    MFT_OUTPUT_DATA_BUFFER odb = {};
    odb.dwStreamID = 0;
    odb.pSample = out_sample;
    DWORD status = 0;
    HRESULT hr = enc->mft->ProcessOutput(0, 1, &odb, &status);
    SafeRelease(odb.pEvents);

    if (SUCCEEDED(hr) && odb.pSample) {
        IMFMediaBuffer *contig = nullptr;
        if (SUCCEEDED(odb.pSample->ConvertToContiguousBuffer(&contig)) && contig) {
            BYTE *ptr = nullptr;
            DWORD cur_len = 0;
            if (SUCCEEDED(contig->Lock(&ptr, nullptr, &cur_len)) && ptr && cur_len > 0) {
                LONGLONG hns = 0;
                odb.pSample->GetSampleTime(&hns);
                uint64_t pts_us = hns > 0 ? (uint64_t)(hns / 10) : lr_win_monotonic_us();
                UINT32 clean_pt = 0;
                bool is_kf = (SUCCEEDED(odb.pSample->GetUINT32(MFSampleExtension_CleanPoint, &clean_pt)) && clean_pt != 0) ||
                             has_annexb_keyframe(ptr, cur_len, enc->is_hevc);
                if (cb) {
                    InterlockedIncrement(&g_lr_win_out_pkts);
                    cb(
                        ctx,
                        ptr,
                        cur_len,
                        enc->width,
                        enc->height,
                        pts_us,
                        is_kf,
                        enc->is_hevc ? LR_WIN_CODEC_H265 : LR_WIN_CODEC_H264
                    );
                }
                contig->Unlock();
            }
            SafeRelease(contig);
        }
    }

    if (mft_provides) {
        SafeRelease(odb.pSample);
    } else {
        SafeRelease(out_buf);
        SafeRelease(out_sample);
    }
    return hr;
}

static bool mf_encoder_drain_events(
    WinMfEncoder *enc,
    LRWinEncodedPacketCb cb,
    void *ctx
) {
    if (!enc || !enc->is_async || !enc->evt_gen || !enc->evt_relay) return true;
    for (int i = 0; i < 32; i++) {
        IMFAsyncResult *pending = enc->evt_relay->take_pending();
        if (!pending) {
            if (!enc->evt_armed) {
                return mf_encoder_arm_event(enc);
            }
            break;
        }
        enc->evt_armed = false;
        IMFMediaEvent *evt = nullptr;
        HRESULT hr = enc->evt_gen->EndGetEvent(pending, &evt);
        SafeRelease(pending);
        if (FAILED(hr) || !evt) {
            return false;
        }
        MediaEventType met = MEUnknown;
        evt->GetType(&met);
        SafeRelease(evt);

        if (met == METransformNeedInput) {
            enc->need_input_credits++;
        } else if (met == METransformHaveOutput) {
            (void)mf_encoder_try_drain_output(enc, cb, ctx);
            mf_encoder_pop_in_flight(enc);
        } else if (met == MEError) {
            return false;
        }

        if (!mf_encoder_arm_event(enc)) {
            return false;
        }
    }
    return true;
}

static bool mf_encoder_wait_for_events(
    WinMfEncoder *enc,
    HANDLE stop_event,
    uint64_t wait_us,
    bool stop_when_credit_ready,
    LRWinEncodedPacketCb cb,
    void *ctx
) {
    if (!enc || !enc->is_async || !enc->evt_relay) return true;
    uint64_t deadline_us = lr_win_monotonic_us() + wait_us;
    while (true) {
        if (!mf_encoder_drain_events(enc, cb, ctx)) {
            return false;
        }
        uint64_t now_us = lr_win_monotonic_us();
        if (stop_when_credit_ready) {
            mf_encoder_prune_in_flight(enc, now_us);
            bool stalled = (enc->in_flight_len >= 3);
            if (enc->need_input_credits > 0 && !stalled) {
                return true;
            }
        }
        if (now_us >= deadline_us) {
            return true;
        }
        DWORD rem_ms = (DWORD)((deadline_us - now_us + 999ULL) / 1000ULL);
        if (rem_ms == 0) rem_ms = 1;
        if (rem_ms > 50) rem_ms = 50;
        HANDLE handles[2] = { stop_event, enc->evt_relay->wake_event };
        DWORD wr = WaitForMultipleObjects(stop_event ? 2 : 1, stop_event ? handles : &handles[1], FALSE, rem_ms);
        if (wr == WAIT_FAILED || (stop_event && wr == WAIT_OBJECT_0)) {
            return false;
        }
        if (wr == WAIT_TIMEOUT) {
            if (!mf_encoder_drain_events(enc, cb, ctx)) {
                return false;
            }
            continue;
        }
    }
}

static bool mf_encoder_submit_sample(
    WinMfEncoder *enc,
    IMFSample *sample,
    bool force_keyframe,
    HANDLE stop_event,
    LRWinEncodedPacketCb cb,
    void *ctx,
    bool *submitted_out = nullptr
) {
    if (submitted_out) *submitted_out = false;
    if (!enc || !enc->mft || !sample) return false;

    if (enc->is_async) {
        if (!mf_encoder_drain_events(enc, cb, ctx)) {
            return false;
        }
        if (enc->need_input_credits == 0) {
            uint64_t max_wait_us = 4000ULL;
            if (!mf_encoder_wait_for_events(enc, stop_event, max_wait_us, true, cb, ctx)) {
                return false;
            }
        }
        if (enc->need_input_credits == 0) {
            return true; // Skip frame cleanly rather than deadlocking encoder.
        }
    }

    if (force_keyframe && enc->codec_api) {
        set_codec_api_u32(enc->codec_api, CODECAPI_AVEncVideoForceKeyFrame, 1);
    }

    HRESULT hr = enc->mft->ProcessInput(0, sample, 0);
    if (FAILED(hr)) {
        return false;
    }
    if (submitted_out) *submitted_out = true;

    if (enc->is_async) {
        if (enc->need_input_credits > 0) enc->need_input_credits--;
        mf_encoder_push_in_flight(enc, lr_win_monotonic_us());
        return mf_encoder_drain_events(enc, cb, ctx);
    }

    for (int i = 0; i < 8; i++) {
        if (mf_encoder_try_drain_output(enc, cb, ctx) == MF_E_TRANSFORM_NEED_MORE_INPUT) {
            break;
        }
    }
    return true;
}

// GPU BGRA -> NV12 converter using D3D11 Video Processor with a 6-slot ring
// so async encoders never read a texture that is being overwritten by the next frame.
static const uint32_t LR_NV12_RING_SIZE = 6;

struct WinGpuVp {
    ID3D11VideoDevice *vdev;
    ID3D11VideoContext *vctx;
    ID3D11VideoProcessorEnumerator *vpenum;
    ID3D11VideoProcessor *vp;
    ID3D11Texture2D *nv12_tex[LR_NV12_RING_SIZE];
    ID3D11VideoProcessorOutputView *out_view[LR_NV12_RING_SIZE];
    ID3D11Texture2D *cached_src_tex;
    ID3D11VideoProcessorInputView *cached_in_view;
    uint32_t ring_idx;
    uint32_t src_w, src_h;
    uint32_t dst_w, dst_h;
};

static void gpu_vp_invalidate_input(WinGpuVp *vp) {
    if (!vp) return;
    SafeRelease(vp->cached_in_view);
    vp->cached_src_tex = nullptr;
}

static void gpu_vp_destroy(WinGpuVp *vp) {
    if (!vp) return;
    gpu_vp_invalidate_input(vp);
    for (uint32_t i = 0; i < LR_NV12_RING_SIZE; i++) {
        SafeRelease(vp->out_view[i]);
        SafeRelease(vp->nv12_tex[i]);
    }
    SafeRelease(vp->vp);
    SafeRelease(vp->vpenum);
    SafeRelease(vp->vctx);
    SafeRelease(vp->vdev);
    memset(vp, 0, sizeof(*vp));
}

static bool gpu_vp_ensure(
    WinGpuVp *vp,
    ID3D11Device *dev,
    ID3D11DeviceContext *ctx,
    uint32_t src_w,
    uint32_t src_h,
    uint32_t dst_w,
    uint32_t dst_h
) {
    if (!dev || !ctx) return false;
    if (vp->vp && vp->nv12_tex[0] && vp->src_w == src_w && vp->src_h == src_h &&
        vp->dst_w == dst_w && vp->dst_h == dst_h) {
        return true;
    }
    gpu_vp_destroy(vp);

    HRESULT qi_vdev = dev->QueryInterface(__uuidof(ID3D11VideoDevice), (void **)&vp->vdev);
    if (FAILED(qi_vdev) || !vp->vdev) {
        if (lr_win_video_stats_enabled()) {
            fprintf(stderr, "[lr-win-vid] gpu_vp_ensure QI VideoDevice failed hr=0x%08lx\n", (unsigned long)qi_vdev);
            fflush(stderr);
        }
        gpu_vp_destroy(vp);
        return false;
    }
    HRESULT qi_vctx = ctx->QueryInterface(__uuidof(ID3D11VideoContext), (void **)&vp->vctx);
    if (FAILED(qi_vctx) || !vp->vctx) {
        if (lr_win_video_stats_enabled()) {
            fprintf(stderr, "[lr-win-vid] gpu_vp_ensure QI VideoContext failed hr=0x%08lx\n", (unsigned long)qi_vctx);
            fflush(stderr);
        }
        gpu_vp_destroy(vp);
        return false;
    }

    D3D11_VIDEO_PROCESSOR_CONTENT_DESC cd = {};
    cd.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
    cd.InputWidth = src_w;
    cd.InputHeight = src_h;
    cd.OutputWidth = dst_w;
    cd.OutputHeight = dst_h;
    cd.Usage = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
    HRESULT enum_hr = vp->vdev->CreateVideoProcessorEnumerator(&cd, &vp->vpenum);
    if (FAILED(enum_hr) || !vp->vpenum) {
        if (lr_win_video_stats_enabled()) {
            fprintf(stderr, "[lr-win-vid] gpu_vp_ensure CreateVideoProcessorEnumerator(%ux%u->%ux%u) failed hr=0x%08lx\n",
                    src_w, src_h, dst_w, dst_h, (unsigned long)enum_hr);
            fflush(stderr);
        }
        gpu_vp_destroy(vp);
        return false;
    }
    HRESULT cp_hr = vp->vdev->CreateVideoProcessor(vp->vpenum, 0, &vp->vp);
    if (FAILED(cp_hr) || !vp->vp) {
        if (lr_win_video_stats_enabled()) {
            fprintf(stderr, "[lr-win-vid] gpu_vp_ensure CreateVideoProcessor failed hr=0x%08lx\n", (unsigned long)cp_hr);
            fflush(stderr);
        }
        gpu_vp_destroy(vp);
        return false;
    }

    RECT src_rc = { 0, 0, (LONG)src_w, (LONG)src_h };
    RECT dst_rc = { 0, 0, (LONG)dst_w, (LONG)dst_h };
    vp->vctx->VideoProcessorSetStreamSourceRect(vp->vp, 0, TRUE, &src_rc);
    vp->vctx->VideoProcessorSetStreamDestRect(vp->vp, 0, TRUE, &dst_rc);
    vp->vctx->VideoProcessorSetOutputTargetRect(vp->vp, TRUE, &dst_rc);
    // Disable driver auto-denoise/contrast/sharpening to keep desktop text crisp and reduce GPU time.
    vp->vctx->VideoProcessorSetStreamAutoProcessingMode(vp->vp, 0, FALSE);

    // Match Full-Range RGB desktop capture to BT.709 Studio-Range NV12 encoder input.
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE in_cs = {};
    in_cs.Usage = 0;
    in_cs.RGB_Range = 0;
    in_cs.Nominal_Range = D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255;
    vp->vctx->VideoProcessorSetStreamColorSpace(vp->vp, 0, &in_cs);

    D3D11_VIDEO_PROCESSOR_COLOR_SPACE out_cs = {};
    out_cs.Usage = 0;
    out_cs.YCbCr_Matrix = 1;
    out_cs.Nominal_Range = D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235;
    vp->vctx->VideoProcessorSetOutputColorSpace(vp->vp, &out_cs);

    D3D11_TEXTURE2D_DESC td = {};
    td.Width = dst_w;
    td.Height = dst_h;
    td.MipLevels = 1;
    td.ArraySize = 1;
    td.Format = DXGI_FORMAT_NV12;
    td.SampleDesc.Count = 1;
    td.Usage = D3D11_USAGE_DEFAULT;
    td.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;

    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC ovd = {};
    ovd.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
    ovd.Texture2D.MipSlice = 0;

    for (uint32_t i = 0; i < LR_NV12_RING_SIZE; i++) {
        HRESULT tex_hr = dev->CreateTexture2D(&td, nullptr, &vp->nv12_tex[i]);
        if (FAILED(tex_hr) || !vp->nv12_tex[i]) {
            if (lr_win_video_stats_enabled()) {
                fprintf(stderr, "[lr-win-vid] gpu_vp_ensure CreateTexture2D(NV12 %ux%u slot=%u) failed hr=0x%08lx\n",
                        dst_w, dst_h, i, (unsigned long)tex_hr);
                fflush(stderr);
            }
            gpu_vp_destroy(vp);
            return false;
        }
        HRESULT ov_hr = vp->vdev->CreateVideoProcessorOutputView(vp->nv12_tex[i], vp->vpenum, &ovd, &vp->out_view[i]);
        if (FAILED(ov_hr) || !vp->out_view[i]) {
            if (lr_win_video_stats_enabled()) {
                fprintf(stderr, "[lr-win-vid] gpu_vp_ensure CreateVideoProcessorOutputView(slot=%u) failed hr=0x%08lx\n",
                        i, (unsigned long)ov_hr);
                fflush(stderr);
            }
            gpu_vp_destroy(vp);
            return false;
        }
    }

    vp->ring_idx = 0;
    vp->src_w = src_w;
    vp->src_h = src_h;
    vp->dst_w = dst_w;
    vp->dst_h = dst_h;
    return true;
}

static ID3D11Texture2D *gpu_vp_convert(
    WinGpuVp *vp,
    ID3D11Texture2D *bgra_src,
    bool cache_input_view
) {
    if (!vp || !vp->vp || !bgra_src) return nullptr;
    uint32_t slot = vp->ring_idx % LR_NV12_RING_SIZE;
    vp->ring_idx = (slot + 1) % LR_NV12_RING_SIZE;

    ID3D11VideoProcessorInputView *in_view = nullptr;
    bool owns_view = false;
    if (cache_input_view && vp->cached_src_tex == bgra_src && vp->cached_in_view) {
        in_view = vp->cached_in_view;
    } else {
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC ivd = {};
        ivd.FourCC = 0;
        ivd.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
        ivd.Texture2D.MipSlice = 0;
        HRESULT iv_hr = vp->vdev->CreateVideoProcessorInputView(bgra_src, vp->vpenum, &ivd, &in_view);
        if (FAILED(iv_hr) || !in_view) {
            if (lr_win_video_stats_enabled()) {
                D3D11_TEXTURE2D_DESC bd = {};
                bgra_src->GetDesc(&bd);
                fprintf(stderr, "[lr-win-vid] gpu_vp_convert CreateVideoProcessorInputView failed hr=0x%08lx fmt=%u bind=0x%x %ux%u\n",
                        (unsigned long)iv_hr, (unsigned)bd.Format, (unsigned)bd.BindFlags, bd.Width, bd.Height);
                fflush(stderr);
            }
            return nullptr;
        }
        if (cache_input_view) {
            SafeRelease(vp->cached_in_view);
            vp->cached_src_tex = bgra_src;
            vp->cached_in_view = in_view;
        } else {
            owns_view = true;
        }
    }

    D3D11_VIDEO_PROCESSOR_STREAM st = {};
    st.Enable = TRUE;
    st.pInputSurface = in_view;
    HRESULT hr = vp->vctx->VideoProcessorBlt(vp->vp, vp->out_view[slot], 0, 1, &st);
    if (FAILED(hr) && lr_win_video_stats_enabled()) {
        fprintf(stderr, "[lr-win-vid] gpu_vp_convert VideoProcessorBlt failed hr=0x%08lx\n", (unsigned long)hr);
        fflush(stderr);
    }
    if (owns_view) {
        SafeRelease(in_view);
    }
    return SUCCEEDED(hr) ? vp->nv12_tex[slot] : nullptr;
}

// Helper: capture desktop frame via GDI BitBlt fallback into tight BGRA buffer.
static bool capture_gdi_bgra(
    uint32_t display_id,
    bool show_cursor,
    uint8_t **buf_io,
    size_t *cap_io,
    uint32_t *w_out,
    uint32_t *h_out
) {
    RECT rc = {};
    if (!lr_win_get_display_device_name(display_id, nullptr, &rc, nullptr)) {
        rc.left = 0;
        rc.top = 0;
        rc.right = GetSystemMetrics(SM_CXSCREEN);
        rc.bottom = GetSystemMetrics(SM_CYSCREEN);
    }
    int w = rc.right - rc.left;
    int h = rc.bottom - rc.top;
    if (w < 2 || h < 2) return false;

    size_t need = (size_t)w * (size_t)h * 4;
    if (*cap_io < need) {
        uint8_t *nb = (uint8_t *)realloc(*buf_io, need);
        if (!nb) return false;
        *buf_io = nb;
        *cap_io = need;
    }

    HDC screen_dc = GetDC(nullptr);
    HDC mem_dc = CreateCompatibleDC(screen_dc);
    BITMAPINFO bmi = {};
    bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h; // top-down
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    void *bits = nullptr;
    HBITMAP bmp = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &bits, nullptr, 0);
    bool ok = false;
    if (bmp && bits) {
        HGDIOBJ old = SelectObject(mem_dc, bmp);
        if (BitBlt(mem_dc, 0, 0, w, h, screen_dc, rc.left, rc.top, SRCCOPY | CAPTUREBLT)) {
            if (show_cursor) {
                CURSORINFO ci = {};
                ci.cbSize = sizeof(ci);
                if (GetCursorInfo(&ci) && (ci.flags & CURSOR_SHOWING) && ci.hCursor) {
                    ICONINFO ii = {};
                    int hx = 0, hy = 0;
                    if (GetIconInfo(ci.hCursor, &ii)) {
                        hx = (int)ii.xHotspot;
                        hy = (int)ii.yHotspot;
                        if (ii.hbmMask) DeleteObject(ii.hbmMask);
                        if (ii.hbmColor) DeleteObject(ii.hbmColor);
                    }
                    DrawIconEx(
                        mem_dc,
                        ci.ptScreenPos.x - rc.left - hx,
                        ci.ptScreenPos.y - rc.top - hy,
                        ci.hCursor,
                        0,
                        0,
                        0,
                        nullptr,
                        DI_NORMAL
                    );
                }
            }
            memcpy(*buf_io, bits, need);
            *w_out = (uint32_t)w;
            *h_out = (uint32_t)h;
            ok = true;
        }
        SelectObject(mem_dc, old);
        DeleteObject(bmp);
    }
    DeleteDC(mem_dc);
    ReleaseDC(nullptr, screen_dc);
    return ok;
}

static IMFSample *build_nv12_sample_from_cpu(
    const uint8_t *src_bgra,
    uint32_t src_w,
    uint32_t src_h,
    uint32_t src_stride,
    uint32_t dst_w,
    uint32_t dst_h,
    uint64_t pts_us,
    uint32_t fps
) {
    uint64_t nv12_size64 = (uint64_t)dst_w * (uint64_t)dst_h * 3ULL / 2ULL;
    if (nv12_size64 == 0 || nv12_size64 > UINT32_MAX) return nullptr;
    DWORD nv12_size = (DWORD)nv12_size64;
    IMFMediaBuffer *buf = nullptr;
    if (FAILED(MFCreateMemoryBuffer(nv12_size, &buf)) || !buf) return nullptr;
    BYTE *dst = nullptr;
    if (FAILED(buf->Lock(&dst, nullptr, nullptr)) || !dst) {
        SafeRelease(buf);
        return nullptr;
    }
    bgra_to_nv12_cpu(
        src_bgra,
        src_w,
        src_h,
        src_stride,
        dst,
        dst_w,
        dst + (size_t)dst_w * dst_h,
        dst_w,
        dst_w,
        dst_h
    );
    buf->Unlock();
    buf->SetCurrentLength(nv12_size);

    IMFSample *sample = nullptr;
    if (FAILED(MFCreateSample(&sample)) || !sample) {
        SafeRelease(buf);
        return nullptr;
    }
    sample->AddBuffer(buf);
    sample->SetSampleTime((LONGLONG)pts_us * 10);
    sample->SetSampleDuration((LONGLONG)(10000000ULL / (fps > 0 ? fps : 60)));
    SafeRelease(buf);
    return sample;
}

static IMFSample *build_nv12_sample_from_tex(
    ID3D11Device *dev,
    ID3D11DeviceContext *ctx,
    ID3D11Texture2D *nv12_tex,
    bool encoder_uses_d3d,
    uint32_t dst_w,
    uint32_t dst_h,
    uint64_t pts_us,
    uint32_t fps,
    ID3D11Texture2D **staging_io
) {
    IMFSample *sample = nullptr;
    if (FAILED(MFCreateSample(&sample)) || !sample) return nullptr;

    IMFMediaBuffer *buf = nullptr;
    if (encoder_uses_d3d) {
        if (FAILED(MFCreateDXGISurfaceBuffer(__uuidof(ID3D11Texture2D), nv12_tex, 0, FALSE, &buf)) || !buf) {
            SafeRelease(sample);
            return nullptr;
        }
        IMF2DBuffer *b2d = nullptr;
        if (SUCCEEDED(buf->QueryInterface(__uuidof(IMF2DBuffer), (void **)&b2d)) && b2d) {
            DWORD len = 0;
            if (SUCCEEDED(b2d->GetContiguousLength(&len))) {
                buf->SetCurrentLength(len);
            }
            SafeRelease(b2d);
        }
    } else {
        if (!*staging_io) {
            D3D11_TEXTURE2D_DESC sd = {};
            sd.Width = dst_w;
            sd.Height = dst_h;
            sd.MipLevels = 1;
            sd.ArraySize = 1;
            sd.Format = DXGI_FORMAT_NV12;
            sd.SampleDesc.Count = 1;
            sd.Usage = D3D11_USAGE_STAGING;
            sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
            if (FAILED(dev->CreateTexture2D(&sd, nullptr, staging_io))) {
                SafeRelease(sample);
                return nullptr;
            }
        }
        ctx->CopyResource(*staging_io, nv12_tex);
        D3D11_MAPPED_SUBRESOURCE map = {};
        if (FAILED(ctx->Map(*staging_io, 0, D3D11_MAP_READ, 0, &map))) {
            SafeRelease(sample);
            return nullptr;
        }
        uint64_t nv12_size64 = (uint64_t)dst_w * (uint64_t)dst_h * 3ULL / 2ULL;
        if (nv12_size64 > 0 && nv12_size64 <= UINT32_MAX &&
            SUCCEEDED(MFCreateMemoryBuffer((DWORD)nv12_size64, &buf)) && buf) {
            DWORD nv12_size = (DWORD)nv12_size64;
            BYTE *dst = nullptr;
            if (SUCCEEDED(buf->Lock(&dst, nullptr, nullptr)) && dst) {
                const uint8_t *sy = (const uint8_t *)map.pData;
                for (uint32_t y = 0; y < dst_h; y++) {
                    memcpy(dst + (size_t)y * dst_w, sy + (size_t)y * map.RowPitch, dst_w);
                }
                const uint8_t *suv = sy + (size_t)dst_h * map.RowPitch;
                uint8_t *duv = dst + (size_t)dst_w * dst_h;
                for (uint32_t y = 0; y < dst_h / 2; y++) {
                    memcpy(duv + (size_t)y * dst_w, suv + (size_t)y * map.RowPitch, dst_w);
                }
                buf->Unlock();
                buf->SetCurrentLength(nv12_size);
            } else {
                SafeRelease(buf);
            }
        }
        ctx->Unmap(*staging_io, 0);
        if (!buf) {
            SafeRelease(sample);
            return nullptr;
        }
    }

    sample->AddBuffer(buf);
    sample->SetSampleTime((LONGLONG)pts_us * 10);
    sample->SetSampleDuration((LONGLONG)(10000000ULL / (fps > 0 ? fps : 60)));
    SafeRelease(buf);
    return sample;
}

// ============================================================================
// Helper: DXGI Desktop Duplication cursor state & CPU sub-rect compositing
// ============================================================================

struct WinDxgiCursorState {
    bool visible;
    INT x;
    INT y;
    DXGI_OUTDUPL_POINTER_SHAPE_INFO shape_info;
    uint8_t *shape_buf;
    size_t shape_cap;
    UINT shape_len;
    ID3D11Texture2D *bgra_composited;
    ID3D11Texture2D *cursor_staging;
    uint32_t staging_w;
    uint32_t staging_h;
    uint8_t *blend_buf;
    size_t blend_cap;
    uint64_t last_bgra_gen;
    uint64_t last_cursor_gen;
    bool has_prev_box;
    D3D11_BOX prev_box;
};

static void cursor_state_release_textures(WinDxgiCursorState *cs) {
    if (!cs) return;
    SafeRelease(cs->bgra_composited);
    SafeRelease(cs->cursor_staging);
    cs->staging_w = 0;
    cs->staging_h = 0;
    cs->last_bgra_gen = 0;
    cs->last_cursor_gen = 0;
    cs->has_prev_box = false;
    memset(&cs->prev_box, 0, sizeof(cs->prev_box));
}

static void cursor_state_destroy(WinDxgiCursorState *cs) {
    if (!cs) return;
    cursor_state_release_textures(cs);
    free(cs->shape_buf);
    cs->shape_buf = nullptr;
    cs->shape_cap = 0;
    cs->shape_len = 0;
    free(cs->blend_buf);
    cs->blend_buf = nullptr;
    cs->blend_cap = 0;
    cs->visible = false;
}

static void scale_bgra_nearest(
    const uint8_t *src,
    uint32_t src_w,
    uint32_t src_h,
    uint32_t src_stride,
    uint8_t *dst,
    uint32_t dst_w,
    uint32_t dst_h
) {
    if (!src || !dst || src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0) return;
    if (src_w == dst_w && src_h == dst_h) {
        for (uint32_t y = 0; y < dst_h; y++) {
            memcpy(dst + (size_t)y * dst_w * 4, src + (size_t)y * src_stride, (size_t)dst_w * 4);
        }
        return;
    }
    for (uint32_t y = 0; y < dst_h; y++) {
        uint32_t sy = (uint32_t)((uint64_t)y * src_h / dst_h);
        if (sy >= src_h) sy = src_h - 1;
        const uint8_t *srow = src + (size_t)sy * src_stride;
        uint8_t *drow = dst + (size_t)y * dst_w * 4;
        for (uint32_t x = 0; x < dst_w; x++) {
            uint32_t sx = (uint32_t)((uint64_t)x * src_w / dst_w);
            if (sx >= src_w) sx = src_w - 1;
            memcpy(drow + (size_t)x * 4, srow + (size_t)sx * 4, 4);
        }
    }
}

static ID3D11Texture2D *composite_dxgi_cursor_bgra(
    ID3D11Device *dev,
    ID3D11DeviceContext *ctx,
    ID3D11Texture2D *bgra_copy,
    const D3D11_TEXTURE2D_DESC *copy_desc,
    uint32_t src_w,
    uint32_t src_h,
    uint64_t bgra_gen,
    uint64_t cursor_gen,
    WinGpuVp *vp,
    WinDxgiCursorState *cs
) {
    if (!dev || !ctx || !bgra_copy || !copy_desc || !is_bgra8_format(copy_desc->Format) || !cs ||
        !cs->visible || !cs->shape_buf || cs->shape_len == 0 ||
        cs->shape_info.Width == 0 || cs->shape_info.Height == 0) {
        return bgra_copy;
    }

    if (cs->bgra_composited && cs->last_bgra_gen == bgra_gen && cs->last_cursor_gen == cursor_gen) {
        return cs->bgra_composited;
    }

    uint32_t cur_w = cs->shape_info.Width;
    uint32_t cur_h = cs->shape_info.Height;
    bool is_mono = (cs->shape_info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME);
    if (is_mono) {
        cur_h /= 2;
        if (cur_h == 0) return bgra_copy;
    }

    int64_t x0 = (int64_t)cs->x;
    int64_t y0 = (int64_t)cs->y;
    int64_t x1 = x0 + (int64_t)cur_w;
    int64_t y1 = y0 + (int64_t)cur_h;
    int64_t cx0 = x0 < 0 ? 0 : x0;
    int64_t cy0 = y0 < 0 ? 0 : y0;
    int64_t cx1 = x1 > (int64_t)src_w ? (int64_t)src_w : x1;
    int64_t cy1 = y1 > (int64_t)src_h ? (int64_t)src_h : y1;
    if (cx1 <= cx0 || cy1 <= cy0) {
        return bgra_copy;
    }

    uint32_t clip_w = (uint32_t)(cx1 - cx0);
    uint32_t clip_h = (uint32_t)(cy1 - cy0);
    bool newly_created = false;
    if (!cs->bgra_composited) {
        if (vp) gpu_vp_invalidate_input(vp);
        D3D11_TEXTURE2D_DESC cd = *copy_desc;
        cd.MipLevels = 1;
        cd.ArraySize = 1;
        cd.SampleDesc.Count = 1;
        cd.SampleDesc.Quality = 0;
        // D3D11 VideoProcessorInputView rejects standalone SHADER_RESOURCE with E_INVALIDARG.
        cd.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        cd.MiscFlags = 0;
        cd.Usage = D3D11_USAGE_DEFAULT;
        cd.CPUAccessFlags = 0;
        if (FAILED(dev->CreateTexture2D(&cd, nullptr, &cs->bgra_composited)) || !cs->bgra_composited) {
            return bgra_copy;
        }
        newly_created = true;
    }
    if (!cs->cursor_staging || cs->staging_w < clip_w || cs->staging_h < clip_h) {
        SafeRelease(cs->cursor_staging);
        uint32_t sw = clip_w > cs->staging_w ? clip_w : cs->staging_w;
        uint32_t sh = clip_h > cs->staging_h ? clip_h : cs->staging_h;
        if (sw < 64) sw = 64;
        if (sh < 64) sh = 64;
        D3D11_TEXTURE2D_DESC sd = *copy_desc;
        sd.Width = sw;
        sd.Height = sh;
        sd.MipLevels = 1;
        sd.ArraySize = 1;
        sd.BindFlags = 0;
        sd.MiscFlags = 0;
        sd.Usage = D3D11_USAGE_STAGING;
        sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        if (FAILED(dev->CreateTexture2D(&sd, nullptr, &cs->cursor_staging)) || !cs->cursor_staging) {
            return bgra_copy;
        }
        cs->staging_w = sw;
        cs->staging_h = sh;
    }

    size_t blend_need = (size_t)clip_w * (size_t)clip_h * 4;
    if (blend_need > cs->blend_cap) {
        uint8_t *nb = (uint8_t *)realloc(cs->blend_buf, blend_need);
        if (!nb) return bgra_copy;
        cs->blend_buf = nb;
        cs->blend_cap = blend_need;
    }

    if (newly_created || cs->last_bgra_gen != bgra_gen || !cs->has_prev_box) {
        ctx->CopyResource(cs->bgra_composited, bgra_copy);
    } else {
        // Desktop pixels did not change: restore only the previous cursor bounding box.
        ctx->CopySubresourceRegion(
            cs->bgra_composited,
            0,
            cs->prev_box.left,
            cs->prev_box.top,
            0,
            bgra_copy,
            0,
            &cs->prev_box
        );
    }

    D3D11_BOX src_box = { (UINT)cx0, (UINT)cy0, 0, (UINT)cx1, (UINT)cy1, 1 };
    ctx->CopySubresourceRegion(cs->cursor_staging, 0, 0, 0, 0, bgra_copy, 0, &src_box);

    D3D11_MAPPED_SUBRESOURCE map = {};
    if (FAILED(ctx->Map(cs->cursor_staging, 0, D3D11_MAP_READ, 0, &map)) || !map.pData) {
        return bgra_copy;
    }

    uint32_t pitch = cs->shape_info.Pitch;
    for (uint32_t ry = 0; ry < clip_h; ry++) {
        uint32_t sy = (uint32_t)(cy0 + (int64_t)ry - y0);
        const uint8_t *bg_row = (const uint8_t *)map.pData + (size_t)ry * map.RowPitch;
        uint8_t *out_row = cs->blend_buf + (size_t)ry * clip_w * 4;
        memcpy(out_row, bg_row, (size_t)clip_w * 4);

        for (uint32_t rx = 0; rx < clip_w; rx++) {
            uint32_t sx = (uint32_t)(cx0 + (int64_t)rx - x0);
            uint8_t *dst_px = out_row + (size_t)rx * 4;

            if (is_mono) {
                size_t and_off = (size_t)sy * pitch + (sx >> 3);
                size_t xor_off = (size_t)(sy + cur_h) * pitch + (sx >> 3);
                if (and_off >= cs->shape_len || xor_off >= cs->shape_len) continue;
                uint8_t mask_bit = (uint8_t)(0x80u >> (sx & 7));
                bool and_set = (cs->shape_buf[and_off] & mask_bit) != 0;
                bool xor_set = (cs->shape_buf[xor_off] & mask_bit) != 0;
                if (!and_set && !xor_set) {
                    dst_px[0] = 0;
                    dst_px[1] = 0;
                    dst_px[2] = 0;
                    dst_px[3] = 255;
                } else if (!and_set && xor_set) {
                    dst_px[0] = 255;
                    dst_px[1] = 255;
                    dst_px[2] = 255;
                    dst_px[3] = 255;
                } else if (and_set && xor_set) {
                    dst_px[0] = (uint8_t)(dst_px[0] ^ 0xFF);
                    dst_px[1] = (uint8_t)(dst_px[1] ^ 0xFF);
                    dst_px[2] = (uint8_t)(dst_px[2] ^ 0xFF);
                    dst_px[3] = 255;
                }
            } else if (cs->shape_info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR) {
                size_t off = (size_t)sy * pitch + (size_t)sx * 4;
                if (off + 4 > cs->shape_len) continue;
                const uint8_t *sp = cs->shape_buf + off;
                uint32_t a = sp[3];
                if (a == 255) {
                    dst_px[0] = sp[0];
                    dst_px[1] = sp[1];
                    dst_px[2] = sp[2];
                    dst_px[3] = 255;
                } else if (a > 0) {
                    uint32_t inv = 255 - a;
                    dst_px[0] = (uint8_t)((sp[0] * a + dst_px[0] * inv + 127) / 255);
                    dst_px[1] = (uint8_t)((sp[1] * a + dst_px[1] * inv + 127) / 255);
                    dst_px[2] = (uint8_t)((sp[2] * a + dst_px[2] * inv + 127) / 255);
                    dst_px[3] = 255;
                }
            } else if (cs->shape_info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR) {
                size_t off = (size_t)sy * pitch + (size_t)sx * 4;
                if (off + 4 > cs->shape_len) continue;
                const uint8_t *sp = cs->shape_buf + off;
                if (sp[3] == 0x00) {
                    dst_px[0] = sp[0];
                    dst_px[1] = sp[1];
                    dst_px[2] = sp[2];
                    dst_px[3] = 255;
                } else if (sp[3] == 0xFF) {
                    dst_px[0] = (uint8_t)(dst_px[0] ^ sp[0]);
                    dst_px[1] = (uint8_t)(dst_px[1] ^ sp[1]);
                    dst_px[2] = (uint8_t)(dst_px[2] ^ sp[2]);
                    dst_px[3] = 255;
                }
            }
        }
    }
    ctx->Unmap(cs->cursor_staging, 0);

    ctx->UpdateSubresource(cs->bgra_composited, 0, &src_box, cs->blend_buf, clip_w * 4, 0);
    cs->prev_box = src_box;
    cs->has_prev_box = true;
    cs->last_bgra_gen = bgra_gen;
    cs->last_cursor_gen = cursor_gen;
    return cs->bgra_composited;
}

static DWORD WINAPI capture_thread_fn(LPVOID param) {
    LRWinCaptureSession *sess = (LRWinCaptureSession *)param;
    HRESULT hr_com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    // Elevate system timer resolution from 15.6 ms to 1 ms for smooth 60-120 FPS capture pacing.
    bool timer_1ms = (timeBeginPeriod(1) == TIMERR_NOERROR);

    AcquireSRWLockShared(&sess->cfg_lock);
    uint32_t cur_did = sess->display_id;
    uint32_t cur_w = even_dim(sess->width, 320);
    uint32_t cur_h = even_dim(sess->height, 240);
    uint32_t cur_fps = clamp_fps(sess->fps);
    uint32_t cur_br = sess->bitrate_kbps > 0 ? sess->bitrate_kbps : 8000;
    int32_t cur_pref = sess->gpu_pref;
    bool cur_hevc = sess->is_hevc;
    ReleaseSRWLockShared(&sess->cfg_lock);

    IDXGIAdapter1 *adapter = nullptr;
    IDXGIOutput1 *output1 = nullptr;
    ID3D11Device *d3d_dev = nullptr;
    ID3D11DeviceContext *d3d_ctx = nullptr;
    IDXGIOutputDuplication *dupl = nullptr;
    ID3D11Texture2D *bgra_copy = nullptr;
    D3D11_TEXTURE2D_DESC bgra_copy_desc = {};
    bool has_bgra_frame = false;
    ID3D11Texture2D *bgra_readback = nullptr;
    uint32_t readback_w = 0, readback_h = 0;
    ID3D11Texture2D *nv12_staging = nullptr;
    WinDxgiCursorState cursor = {};
    WinGpuVp vp = {};
    WinMfEncoder enc = {};
    uint32_t src_w = 0, src_h = 0;
    int32_t capture_vendor_id = 0;

    uint8_t *gdi_buf = nullptr;
    size_t gdi_cap = 0;
    uint8_t *raw_bgra_buf = nullptr;
    size_t raw_bgra_cap = 0;
    uint64_t bgra_gen = 0;
    uint64_t cursor_gen = 0;
    uint64_t last_enc_bgra_gen = 0;
    uint64_t last_enc_cursor_gen = 0;
    int last_enc_show_cursor = -1;
    uint64_t seen_nvenc_gen = lr_win_nvenc_get_gen();
    uint64_t last_dupl_retry_us = 0;
    uint64_t last_enc_retry_us = 0;
    uint64_t enc_retry_backoff_us = 1000000ULL;
    uint64_t start_us = lr_win_monotonic_us();
    uint64_t last_change_us = start_us;
    uint64_t last_enc_us = 0;
    uint64_t next_frame_us = start_us;

    bool stats_on = lr_win_video_stats_enabled();
    uint64_t stats_window_us = start_us;
    uint32_t st_loops = 0, st_dxgi_ok = 0, st_dxgi_to = 0, st_dxgi_err = 0;
    uint32_t st_vp_ok = 0, st_vp_fail = 0, st_gdi = 0, st_sub_ok = 0, st_skip_cred = 0;
    uint64_t st_acq_us = 0, st_vp_us = 0, st_sub_us = 0, st_gdi_us = 0, st_wait_us = 0;
    InterlockedExchange(&g_lr_win_out_pkts, 0);

    auto init_dxgi = [&](uint32_t did) {
        gpu_vp_invalidate_input(&vp);
        SafeRelease(dupl);
        SafeRelease(bgra_copy);
        memset(&bgra_copy_desc, 0, sizeof(bgra_copy_desc));
        has_bgra_frame = false;
        bgra_gen = 0;
        cursor_gen = 0;
        last_enc_bgra_gen = 0;
        last_enc_cursor_gen = 0;
        last_enc_show_cursor = -1;
        last_enc_us = 0;
        last_change_us = lr_win_monotonic_us();
        SafeRelease(bgra_readback);
        readback_w = 0;
        readback_h = 0;
        cursor_state_release_textures(&cursor);
        cursor.visible = false;
        cursor.shape_len = 0;
        SafeRelease(nv12_staging);
        gpu_vp_destroy(&vp);
        SafeRelease(d3d_ctx);
        SafeRelease(d3d_dev);
        SafeRelease(output1);
        SafeRelease(adapter);
        src_w = 0;
        src_h = 0;
        capture_vendor_id = 0;

        RECT rc = {};
        if (!find_dxgi_output_for_display(did, &adapter, &output1, &rc)) {
            if (stats_on) {
                fprintf(stderr, "[lr-win-vid] init_dxgi find_dxgi_output_for_display(%u) failed\n", did);
                fflush(stderr);
            }
            return false;
        }
        if (!create_d3d11_device_for_adapter(adapter, &d3d_dev, &d3d_ctx)) {
            if (stats_on) {
                fprintf(stderr, "[lr-win-vid] init_dxgi create_d3d11_device_for_adapter failed\n");
                fflush(stderr);
            }
            return false;
        }
        HRESULT dup_hr = output1->DuplicateOutput(d3d_dev, &dupl);
        if (FAILED(dup_hr) || !dupl) {
            if (stats_on) {
                fprintf(stderr, "[lr-win-vid] init_dxgi DuplicateOutput failed hr=0x%08lx\n", (unsigned long)dup_hr);
                fflush(stderr);
            }
            return false;
        }
        src_w = (uint32_t)(rc.right - rc.left);
        src_h = (uint32_t)(rc.bottom - rc.top);
        DXGI_ADAPTER_DESC ad_desc = {};
        if (adapter && SUCCEEDED(adapter->GetDesc(&ad_desc))) {
            capture_vendor_id = (int32_t)ad_desc.VendorId;
        }
        if (stats_on) {
            fprintf(stderr, "[lr-win-vid] init_dxgi ok did=%u src=%ux%u vendor=0x%x\n", did, src_w, src_h, capture_vendor_id);
            fflush(stderr);
        }
        return true;
    };

    auto open_encoder = [&]() {
        mf_encoder_destroy(&enc);
        SafeRelease(nv12_staging);
        bool ok = mf_encoder_open(&enc, d3d_dev, capture_vendor_id, cur_w, cur_h, cur_fps, cur_br, cur_pref, cur_hevc);
        if (!ok && cur_hevc) {
            cur_hevc = false;
            ok = mf_encoder_open(&enc, d3d_dev, capture_vendor_id, cur_w, cur_h, cur_fps, cur_br, cur_pref, false);
        }
        if (ok) {
            last_enc_bgra_gen = 0;
            last_enc_cursor_gen = 0;
            last_enc_show_cursor = -1;
            last_enc_us = 0;
            last_change_us = lr_win_monotonic_us();
            enc_retry_backoff_us = 1000000ULL;
            AcquireSRWLockExclusive(&sess->cfg_lock);
            sess->is_hevc = enc.is_hevc;
            ReleaseSRWLockExclusive(&sess->cfg_lock);
            InterlockedExchange(
                &sess->active_codec,
                enc.is_hevc ? LR_WIN_CODEC_H265 : LR_WIN_CODEC_H264
            );
            InterlockedExchangePointer((PVOID volatile *)&sess->encoder_name, (PVOID)enc.name);
        } else {
            InterlockedExchange(&sess->active_codec, LR_WIN_CODEC_RAW_BGRA);
            InterlockedExchangePointer((PVOID volatile *)&sess->encoder_name, (PVOID)"RGBA+LZ4");
        }
        return ok;
    };

    (void)init_dxgi(cur_did);
    (void)open_encoder();
    if (sess->ready_event) {
        SetEvent(sess->ready_event);
    }

    auto recover_encoder_if_needed = [&](bool &force_kf_ref) {
        if (WaitForSingleObject(sess->stop_event, 0) == WAIT_OBJECT_0) {
            return;
        }
        if (d3d_dev && FAILED(d3d_dev->GetDeviceRemovedReason())) {
            (void)init_dxgi(cur_did);
        }
        if (!open_encoder()) {
            last_enc_retry_us = lr_win_monotonic_us();
        }
        force_kf_ref = true;
        InterlockedExchange(&sess->force_kf, 1);
    };

    while (InterlockedCompareExchange(&sess->running, 1, 1) == 1) {
        bool dirty = InterlockedExchange(&sess->dirty_cfg, 0) != 0;
        uint64_t cur_gen = lr_win_nvenc_get_gen();
        bool nvenc_changed = (cur_gen != seen_nvenc_gen);
        if (nvenc_changed) seen_nvenc_gen = cur_gen;

        if (dirty) {
            enc_retry_backoff_us = 1000000ULL;
            AcquireSRWLockShared(&sess->cfg_lock);
            uint32_t ndid = sess->display_id;
            uint32_t nw = even_dim(sess->width, 320);
            uint32_t nh = even_dim(sess->height, 240);
            uint32_t nfps = clamp_fps(sess->fps);
            uint32_t nbr = clamp_bitrate_kbps(sess->bitrate_kbps);
            int32_t npref = sess->gpu_pref;
            bool nhevc = sess->is_hevc;
            ReleaseSRWLockShared(&sess->cfg_lock);

            bool did_changed = (ndid != cur_did);
            // Reopen encoder on FPS change too so MF_MT_FRAME_RATE is renegotiated for rate control.
            bool need_reopen = did_changed || nw != cur_w || nh != cur_h ||
                               nfps != cur_fps || npref != cur_pref || nhevc != cur_hevc || !enc.mft;
            bool bitrate_changed = (nbr != cur_br);
            cur_did = ndid;
            cur_w = nw;
            cur_h = nh;
            cur_fps = nfps;
            cur_br = nbr;
            cur_pref = npref;
            cur_hevc = nhevc;

            if (did_changed) {
                (void)init_dxgi(cur_did);
            }
            if (need_reopen) {
                (void)open_encoder();
                InterlockedExchange(&sess->force_kf, 1);
                next_frame_us = lr_win_monotonic_us();
            } else if (bitrate_changed) {
                if (enc.codec_api) {
                    mf_encoder_update_bitrate_runtime(enc.codec_api, cur_fps, cur_br);
                }
                next_frame_us = lr_win_monotonic_us();
            }
        } else if (nvenc_changed) {
            if (enc.codec_api) {
                mf_encoder_update_bitrate_runtime(enc.codec_api, cur_fps, cur_br);
                InterlockedExchange(&sess->force_kf, 1);
            } else {
                (void)open_encoder();
                InterlockedExchange(&sess->force_kf, 1);
            }
        }

        bool force_kf = InterlockedExchange(&sess->force_kf, 0) != 0;
        bool show_cursor = InterlockedCompareExchange(&sess->show_cursor, 0, 0) != 0;
        bool show_cursor_changed = (last_enc_show_cursor != (show_cursor ? 1 : 0));
        uint64_t now_us = lr_win_monotonic_us();
        uint64_t interval_us = 1000000ULL / clamp_fps(cur_fps);

        if (!dupl && (now_us - last_dupl_retry_us) >= 500000ULL) {
            last_dupl_retry_us = now_us;
            if (init_dxgi(cur_did)) {
                (void)open_encoder();
                force_kf = true;
            }
        }
        if (!enc.mft && (now_us - last_enc_retry_us) >= enc_retry_backoff_us) {
            last_enc_retry_us = now_us;
            if (d3d_dev && FAILED(d3d_dev->GetDeviceRemovedReason())) {
                (void)init_dxgi(cur_did);
            }
            if (!open_encoder() && enc_retry_backoff_us < 10000000ULL) {
                enc_retry_backoff_us *= 2ULL;
                if (enc_retry_backoff_us > 10000000ULL) enc_retry_backoff_us = 10000000ULL;
            }
            force_kf = true;
        }

        if (enc.mft && enc.is_async) {
            if (!mf_encoder_drain_events(&enc, sess->cb, sess->ctx)) {
                recover_encoder_if_needed(force_kf);
            }
        }

        st_loops++;
        bool encoded = false;
        bool submitted_frame = false;
        bool skipped_idle = false;
        bool gpu_vp_failed = false;
        ID3D11Texture2D *src_tex = bgra_copy;
        if (dupl) {
            IDXGIResource *res = nullptr;
            DXGI_OUTDUPL_FRAME_INFO fi = {};
            // Wait up to 8ms when idle so DXGI wakes immediately on clicks/updates while
            // keeping non-blocking pacing during active motion.
            bool is_static_idle = has_bgra_frame && enc.mft && !force_kf && !dirty && !nvenc_changed &&
                                  (bgra_gen == last_enc_bgra_gen) && (cursor_gen == last_enc_cursor_gen) &&
                                  !show_cursor_changed &&
                                  (now_us >= last_change_us) && ((now_us - last_change_us) >= 250000ULL);
            DWORD acquire_ms = (!has_bgra_frame || is_static_idle) ? 8U : 0U;
            uint64_t t_acq0 = stats_on ? lr_win_monotonic_us() : 0;
            HRESULT hr = dupl->AcquireNextFrame(acquire_ms, &fi, &res);
            if (stats_on) st_acq_us += (lr_win_monotonic_us() - t_acq0);
            if (FAILED(hr) && hr != DXGI_ERROR_WAIT_TIMEOUT) {
                st_dxgi_err++;
                gpu_vp_invalidate_input(&vp);
                SafeRelease(res);
                SafeRelease(dupl);
                SafeRelease(bgra_copy);
                memset(&bgra_copy_desc, 0, sizeof(bgra_copy_desc));
                has_bgra_frame = false;
                bgra_gen = 0;
                cursor_gen = 0;
                cursor_state_release_textures(&cursor);
                cursor.visible = false;
                src_tex = nullptr;
            } else if (hr == DXGI_ERROR_WAIT_TIMEOUT) {
                st_dxgi_to++;
            } else if (SUCCEEDED(hr)) {
                st_dxgi_ok++;
                if (fi.LastMouseUpdateTime.QuadPart != 0) {
                    bool next_vis = (fi.PointerPosition.Visible != 0);
                    INT next_x = fi.PointerPosition.Position.x;
                    INT next_y = fi.PointerPosition.Position.y;
                    if (next_vis != cursor.visible || next_x != cursor.x || next_y != cursor.y) {
                        cursor.visible = next_vis;
                        cursor.x = next_x;
                        cursor.y = next_y;
                        cursor_gen++;
                    }
                    if (fi.PointerShapeBufferSize > 0) {
                        if (fi.PointerShapeBufferSize > cursor.shape_cap) {
                            uint8_t *nb = (uint8_t *)realloc(cursor.shape_buf, fi.PointerShapeBufferSize);
                            if (nb) {
                                cursor.shape_buf = nb;
                                cursor.shape_cap = fi.PointerShapeBufferSize;
                            }
                        }
                        if (cursor.shape_buf && cursor.shape_cap >= fi.PointerShapeBufferSize) {
                            UINT req = 0;
                            HRESULT shr = dupl->GetFramePointerShape(
                                (UINT)cursor.shape_cap,
                                cursor.shape_buf,
                                &req,
                                &cursor.shape_info
                            );
                            if (SUCCEEDED(shr)) {
                                cursor.shape_len = req;
                                cursor_gen++;
                            }
                        }
                    }
                }
                if (res && (fi.LastPresentTime.QuadPart != 0 || !has_bgra_frame)) {
                    ID3D11Texture2D *tex = nullptr;
                    if (SUCCEEDED(res->QueryInterface(__uuidof(ID3D11Texture2D), (void **)&tex)) && tex) {
                        D3D11_TEXTURE2D_DESC td = {};
                        tex->GetDesc(&td);
                        if (!bgra_copy || src_w != td.Width || src_h != td.Height ||
                            bgra_copy_desc.Format != td.Format) {
                            gpu_vp_invalidate_input(&vp);
                            SafeRelease(bgra_copy);
                            cursor_state_release_textures(&cursor);
                            SafeRelease(bgra_readback);
                            readback_w = 0;
                            readback_h = 0;
                            src_w = td.Width;
                            src_h = td.Height;
                            D3D11_TEXTURE2D_DESC cd = td;
                            cd.MipLevels = 1;
                            cd.ArraySize = 1;
                            cd.SampleDesc.Count = 1;
                            cd.SampleDesc.Quality = 0;
                            // D3D11 VideoProcessorInputView rejects standalone SHADER_RESOURCE with E_INVALIDARG.
                            cd.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
                            cd.MiscFlags = 0;
                            cd.Usage = D3D11_USAGE_DEFAULT;
                            cd.CPUAccessFlags = 0;
                            if (SUCCEEDED(d3d_dev->CreateTexture2D(&cd, nullptr, &bgra_copy))) {
                                bgra_copy_desc = cd;
                            }
                        }
                        if (bgra_copy) {
                            d3d_ctx->CopyResource(bgra_copy, tex);
                            has_bgra_frame = true;
                            bgra_gen++;
                        }
                        SafeRelease(tex);
                    }
                }
                SafeRelease(res);
                dupl->ReleaseFrame();
            }

            uint64_t post_acq_us = lr_win_monotonic_us();
            bool content_changed = (bgra_gen != last_enc_bgra_gen) || (cursor_gen != last_enc_cursor_gen) ||
                                   show_cursor_changed || force_kf || dirty || nvenc_changed;
            if (content_changed) {
                last_change_us = post_acq_us;
            }
            bool should_encode = !has_bgra_frame || !enc.mft || content_changed ||
                                 (post_acq_us >= last_change_us && (post_acq_us - last_change_us) < 250000ULL) ||
                                 (post_acq_us >= last_enc_us && (post_acq_us - last_enc_us) >= 250000ULL);

            if (bgra_copy && has_bgra_frame && src_w >= 2 && src_h >= 2) {
                if (should_encode) {
                    src_tex = show_cursor
                        ? composite_dxgi_cursor_bgra(
                              d3d_dev,
                              d3d_ctx,
                              bgra_copy,
                              &bgra_copy_desc,
                              src_w,
                              src_h,
                              bgra_gen,
                              cursor_gen,
                              &vp,
                              &cursor
                          )
                        : bgra_copy;
                    if (enc.mft) {
                        bool can_submit = true;
                        if (enc.is_async) {
                            uint64_t wait_us = interval_us / 2ULL;
                            if (wait_us > 4000ULL) wait_us = 4000ULL;
                            uint64_t now_chk = lr_win_monotonic_us();
                            mf_encoder_prune_in_flight(&enc, now_chk);
                            bool stalled = (enc.in_flight_len >= 3);
                            if (enc.need_input_credits == 0 || stalled) {
                                if (!mf_encoder_wait_for_events(
                                        &enc,
                                        sess->stop_event,
                                        wait_us,
                                        true,
                                        sess->cb,
                                        sess->ctx)) {
                                    recover_encoder_if_needed(force_kf);
                                }
                            }
                            can_submit = (enc.mft && bgra_copy && has_bgra_frame &&
                                          (!enc.is_async || enc.need_input_credits > 0));
                            if (!bgra_copy || !has_bgra_frame) {
                                src_tex = nullptr;
                            }
                        }
                        if (!can_submit) {
                            st_skip_cred++;
                        }
                        if (can_submit) {
                            uint64_t t_vp0 = stats_on ? lr_win_monotonic_us() : 0;
                            if (gpu_vp_ensure(&vp, d3d_dev, d3d_ctx, src_w, src_h, cur_w, cur_h)) {
                                ID3D11Texture2D *nv12_out = gpu_vp_convert(&vp, src_tex, true);
                                if (nv12_out) {
                                    if (enc.uses_d3d) {
                                        d3d_ctx->Flush();
                                    }
                                    if (stats_on) {
                                        st_vp_ok++;
                                        st_vp_us += (lr_win_monotonic_us() - t_vp0);
                                    }
                                    uint64_t pts = lr_win_monotonic_us() - start_us;
                                    IMFSample *sample = build_nv12_sample_from_tex(
                                        d3d_dev,
                                        d3d_ctx,
                                        nv12_out,
                                        enc.uses_d3d,
                                        cur_w,
                                        cur_h,
                                        pts,
                                        cur_fps,
                                        &nv12_staging
                                    );
                                    if (sample) {
                                        uint64_t t_sub0 = stats_on ? lr_win_monotonic_us() : 0;
                                        bool sub_ok = false;
                                        if (!mf_encoder_submit_sample(&enc, sample, force_kf, sess->stop_event, sess->cb, sess->ctx, &sub_ok)) {
                                            recover_encoder_if_needed(force_kf);
                                        } else {
                                            encoded = true;
                                            submitted_frame = sub_ok;
                                            if (sub_ok) {
                                                last_enc_bgra_gen = bgra_gen;
                                                last_enc_cursor_gen = cursor_gen;
                                                last_enc_show_cursor = show_cursor ? 1 : 0;
                                                last_enc_us = lr_win_monotonic_us();
                                                st_sub_ok++;
                                            }
                                        }
                                        if (stats_on) st_sub_us += (lr_win_monotonic_us() - t_sub0);
                                        SafeRelease(sample);
                                    }
                                } else {
                                    st_vp_fail++;
                                    gpu_vp_failed = true;
                                }
                            } else {
                                st_vp_fail++;
                                gpu_vp_failed = true;
                            }
                        }
                    }
                } else {
                    skipped_idle = true;
                    encoded = true;
                }
            }
        }

        // Software RgbaLz4 fallback when no Media Foundation encoder is available.
        if (!enc.mft && sess->cb) {
            size_t need = (size_t)cur_w * (size_t)cur_h * 4;
            if (need > raw_bgra_cap) {
                uint8_t *nb = (uint8_t *)realloc(raw_bgra_buf, need);
                if (nb) {
                    raw_bgra_buf = nb;
                    raw_bgra_cap = need;
                }
            }
            bool got_raw = false;
            if (raw_bgra_buf && raw_bgra_cap >= need) {
                if (dupl && src_tex && has_bgra_frame && is_bgra8_format(bgra_copy_desc.Format) &&
                    src_w >= 2 && src_h >= 2 && d3d_dev && d3d_ctx) {
                    if (!bgra_readback || readback_w != src_w || readback_h != src_h) {
                        SafeRelease(bgra_readback);
                        D3D11_TEXTURE2D_DESC sd = bgra_copy_desc;
                        sd.Width = src_w;
                        sd.Height = src_h;
                        sd.MipLevels = 1;
                        sd.ArraySize = 1;
                        sd.BindFlags = 0;
                        sd.MiscFlags = 0;
                        sd.Usage = D3D11_USAGE_STAGING;
                        sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
                        if (SUCCEEDED(d3d_dev->CreateTexture2D(&sd, nullptr, &bgra_readback))) {
                            readback_w = src_w;
                            readback_h = src_h;
                        }
                    }
                    if (bgra_readback) {
                        d3d_ctx->CopyResource(bgra_readback, src_tex);
                        D3D11_MAPPED_SUBRESOURCE map = {};
                        if (SUCCEEDED(d3d_ctx->Map(bgra_readback, 0, D3D11_MAP_READ, 0, &map)) && map.pData) {
                            scale_bgra_nearest(
                                (const uint8_t *)map.pData,
                                src_w,
                                src_h,
                                map.RowPitch,
                                raw_bgra_buf,
                                cur_w,
                                cur_h
                            );
                            d3d_ctx->Unmap(bgra_readback, 0);
                            got_raw = true;
                        }
                    }
                }
                if (!got_raw) {
                    uint32_t gw = 0, gh = 0;
                    if (capture_gdi_bgra(cur_did, show_cursor, &gdi_buf, &gdi_cap, &gw, &gh)) {
                        scale_bgra_nearest(gdi_buf, gw, gh, gw * 4, raw_bgra_buf, cur_w, cur_h);
                        got_raw = true;
                    }
                }
            }
            if (got_raw) {
                uint64_t pts = lr_win_monotonic_us() - start_us;
                InterlockedExchange(&sess->active_codec, LR_WIN_CODEC_RAW_BGRA);
                InterlockedExchangePointer((PVOID volatile *)&sess->encoder_name, (PVOID)"RGBA+LZ4");
                sess->cb(sess->ctx, raw_bgra_buf, need, cur_w, cur_h, pts, true, LR_WIN_CODEC_RAW_BGRA);
                last_enc_bgra_gen = bgra_gen;
                last_enc_cursor_gen = cursor_gen;
                last_enc_show_cursor = show_cursor ? 1 : 0;
                last_enc_us = lr_win_monotonic_us();
                encoded = true;
                submitted_frame = true;
            }
        }

        // Fall back to GDI BitBlt when DXGI duplication is unavailable, during initial
        // idle desktop, or when GPU color conversion fails.
        if (!encoded && enc.mft && (!dupl || !has_bgra_frame || gpu_vp_failed)) {
            uint64_t t_gdi0 = stats_on ? lr_win_monotonic_us() : 0;
            uint32_t gw = 0, gh = 0;
            // Omit cursor when seeding bgra_copy on initial idle desktop so DXGI cursor compositing leaves no ghost.
            bool gdi_cursor = (dupl && !has_bgra_frame) ? false : show_cursor;
            if (capture_gdi_bgra(cur_did, gdi_cursor, &gdi_buf, &gdi_cap, &gw, &gh)) {
                st_gdi++;
                uint64_t pts = lr_win_monotonic_us() - start_us;
                IMFSample *sample = nullptr;
                if (enc.uses_d3d && !gpu_vp_failed && d3d_dev && d3d_ctx) {
                    D3D11_TEXTURE2D_DESC gd = {};
                    gd.Width = gw;
                    gd.Height = gh;
                    gd.MipLevels = 1;
                    gd.ArraySize = 1;
                    gd.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
                    gd.SampleDesc.Count = 1;
                    gd.SampleDesc.Quality = 0;
                    gd.Usage = D3D11_USAGE_DEFAULT;
                    gd.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
                    D3D11_SUBRESOURCE_DATA init = {};
                    init.pSysMem = gdi_buf;
                    init.SysMemPitch = gw * 4;
                    ID3D11Texture2D *gdi_tex = nullptr;
                    if (SUCCEEDED(d3d_dev->CreateTexture2D(&gd, &init, &gdi_tex)) && gdi_tex) {
                        // Seed bgra_copy on initial idle desktop so subsequent frames stay on GPU.
                        if (dupl && !has_bgra_frame) {
                            if (!bgra_copy || src_w != gw || src_h != gh) {
                                gpu_vp_invalidate_input(&vp);
                                SafeRelease(bgra_copy);
                                cursor_state_release_textures(&cursor);
                                if (SUCCEEDED(d3d_dev->CreateTexture2D(&gd, &init, &bgra_copy)) && bgra_copy) {
                                    bgra_copy_desc = gd;
                                    src_w = gw;
                                    src_h = gh;
                                    has_bgra_frame = true;
                                    bgra_gen++;
                                }
                            } else {
                                d3d_ctx->CopyResource(bgra_copy, gdi_tex);
                                has_bgra_frame = true;
                                bgra_gen++;
                            }
                        }
                        if (gpu_vp_ensure(&vp, d3d_dev, d3d_ctx, gw, gh, cur_w, cur_h)) {
                            ID3D11Texture2D *nv12_out = gpu_vp_convert(&vp, gdi_tex, false);
                            if (nv12_out) {
                                d3d_ctx->Flush();
                                sample = build_nv12_sample_from_tex(
                                    d3d_dev,
                                    d3d_ctx,
                                    nv12_out,
                                    true,
                                    cur_w,
                                    cur_h,
                                    pts,
                                    cur_fps,
                                    &nv12_staging
                                );
                            }
                        }
                        SafeRelease(gdi_tex);
                    }
                } else {
                    sample = build_nv12_sample_from_cpu(gdi_buf, gw, gh, gw * 4, cur_w, cur_h, pts, cur_fps);
                }
                if (sample) {
                    bool sub_ok = false;
                    if (!mf_encoder_submit_sample(&enc, sample, force_kf, sess->stop_event, sess->cb, sess->ctx, &sub_ok)) {
                        recover_encoder_if_needed(force_kf);
                    } else if (sub_ok) {
                        submitted_frame = true;
                        last_enc_bgra_gen = bgra_gen;
                        last_enc_cursor_gen = cursor_gen;
                        last_enc_show_cursor = show_cursor ? 1 : 0;
                        last_enc_us = lr_win_monotonic_us();
                    }
                    SafeRelease(sample);
                }
            }
            if (stats_on) st_gdi_us += (lr_win_monotonic_us() - t_gdi0);
        }

        // Preserve keyframe requests if the frame was skipped before ProcessInput.
        if (force_kf && !submitted_frame) {
            InterlockedExchange(&sess->force_kf, 1);
        }

        if (skipped_idle) {
            next_frame_us = lr_win_monotonic_us();
        } else {
            next_frame_us += interval_us;
        }
        uint64_t after_us = lr_win_monotonic_us();
        if (!skipped_idle && after_us + 500ULL < next_frame_us) {
            uint64_t t_wait0 = stats_on ? after_us : 0;
            if (enc.mft && enc.is_async && enc.evt_relay) {
                if (!mf_encoder_wait_for_events(
                        &enc,
                        sess->stop_event,
                        next_frame_us - after_us,
                        false,
                        sess->cb,
                        sess->ctx)) {
                    if (WaitForSingleObject(sess->stop_event, 0) == WAIT_OBJECT_0) {
                        break;
                    }
                    recover_encoder_if_needed(force_kf);
                }
            } else {
                DWORD sleep_ms = (DWORD)((next_frame_us - after_us) / 1000ULL);
                if (sleep_ms > 50) sleep_ms = 50;
                if (sleep_ms > 0) {
                    WaitForSingleObject(sess->stop_event, sleep_ms);
                }
            }
            if (stats_on) st_wait_us += (lr_win_monotonic_us() - t_wait0);
        } else if (after_us > next_frame_us + interval_us * 2) {
            next_frame_us = after_us;
        }

        if (stats_on && (lr_win_monotonic_us() - stats_window_us) >= 1000000ULL) {
            LONG out_pkts = InterlockedExchange(&g_lr_win_out_pkts, 0);
            uint32_t acq_div = (st_dxgi_ok + st_dxgi_to + st_dxgi_err) ? (st_dxgi_ok + st_dxgi_to + st_dxgi_err) : 1;
            uint32_t vp_div = st_vp_ok ? st_vp_ok : 1;
            uint32_t sub_div = st_sub_ok ? st_sub_ok : 1;
            uint32_t gdi_div = st_gdi ? st_gdi : 1;
            uint32_t loop_div = st_loops ? st_loops : 1;
            fprintf(
                stderr,
                "[lr-win-vid] loops=%u dxgi_ok=%u dxgi_to=%u dxgi_err=%u has_bgra=%d vp_ok=%u vp_fail=%u gdi=%u sub_ok=%u skip_cred=%u out_pkts=%ld "
                "avg_acq_us=%llu avg_vp_us=%llu avg_sub_us=%llu avg_gdi_us=%llu avg_wait_us=%llu %ux%u@%u in_flight=%u credits=%u uses_d3d=%d\n",
                st_loops, st_dxgi_ok, st_dxgi_to, st_dxgi_err, (int)has_bgra_frame,
                st_vp_ok, st_vp_fail, st_gdi, st_sub_ok, st_skip_cred, (long)out_pkts,
                (unsigned long long)(st_acq_us / acq_div),
                (unsigned long long)(st_vp_us / vp_div),
                (unsigned long long)(st_sub_us / sub_div),
                (unsigned long long)(st_gdi_us / gdi_div),
                (unsigned long long)(st_wait_us / loop_div),
                cur_w, cur_h, cur_fps, enc.in_flight_len, enc.need_input_credits, (int)enc.uses_d3d
            );
            fflush(stderr);
            stats_window_us = lr_win_monotonic_us();
            st_loops = st_dxgi_ok = st_dxgi_to = st_dxgi_err = 0;
            st_vp_ok = st_vp_fail = st_gdi = st_sub_ok = st_skip_cred = 0;
            st_acq_us = st_vp_us = st_sub_us = st_gdi_us = st_wait_us = 0;
        }
    }

    free(raw_bgra_buf);
    free(gdi_buf);
    mf_encoder_destroy(&enc);
    cursor_state_destroy(&cursor);
    SafeRelease(bgra_readback);
    SafeRelease(nv12_staging);
    gpu_vp_destroy(&vp);
    SafeRelease(bgra_copy);
    SafeRelease(dupl);
    SafeRelease(d3d_ctx);
    SafeRelease(d3d_dev);
    SafeRelease(output1);
    SafeRelease(adapter);

    if (timer_1ms) timeEndPeriod(1);
    if (SUCCEEDED(hr_com)) CoUninitialize();
    return 0;
}

LRWinCaptureSession *lr_win_capture_start(
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool is_hevc,
    LRWinEncodedPacketCb cb,
    void *ctx
) {
    if (!cb || !lr_mf_acquire()) return nullptr;
    lr_win_init_dpi_awareness();

    LRWinCaptureSession *sess = (LRWinCaptureSession *)calloc(1, sizeof(LRWinCaptureSession));
    if (!sess) {
        lr_mf_release();
        return nullptr;
    }
    InitializeSRWLock(&sess->cfg_lock);
    sess->cb = cb;
    sess->ctx = ctx;
    sess->running = 1;
    sess->force_kf = 1;
    sess->show_cursor = 1;
    sess->display_id = display_id;
    sess->width = even_dim(width, 320);
    sess->height = even_dim(height, 240);
    sess->fps = clamp_fps(fps);
    sess->bitrate_kbps = clamp_bitrate_kbps(bitrate_kbps);
    sess->gpu_pref = gpu_pref;
    sess->is_hevc = is_hevc;
    sess->active_codec = is_hevc ? LR_WIN_CODEC_H265 : LR_WIN_CODEC_H264;
    sess->encoder_name = is_hevc ? "MF H.265" : "MF H.264";

    sess->stop_event = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    sess->ready_event = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!sess->stop_event || !sess->ready_event) {
        if (sess->stop_event) CloseHandle(sess->stop_event);
        if (sess->ready_event) CloseHandle(sess->ready_event);
        free(sess);
        lr_mf_release();
        return nullptr;
    }
    sess->thread = CreateThread(nullptr, 0, capture_thread_fn, sess, 0, nullptr);
    if (!sess->thread) {
        CloseHandle(sess->ready_event);
        CloseHandle(sess->stop_event);
        free(sess);
        lr_mf_release();
        return nullptr;
    }
    // Wait briefly for initial DXGI + encoder open so SessionReady reports the real backend.
    WaitForSingleObject(sess->ready_event, 2500);
    return sess;
}

const char *lr_win_capture_encoder_name(const LRWinCaptureSession *sess) {
    if (!sess) return "";
    const char *p = (const char *)InterlockedCompareExchangePointer(
        (PVOID volatile *)&sess->encoder_name,
        nullptr,
        nullptr
    );
    return p ? p : "";
}

bool lr_win_capture_is_hevc(const LRWinCaptureSession *sess) {
    return lr_win_capture_active_codec(sess) == LR_WIN_CODEC_H265;
}

uint8_t lr_win_capture_active_codec(const LRWinCaptureSession *sess) {
    if (!sess) return 0;
    return (uint8_t)InterlockedCompareExchange((volatile LONG *)&sess->active_codec, 0, 0);
}

bool lr_win_capture_reconfigure(
    LRWinCaptureSession *sess,
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps
) {
    if (!sess) return false;
    uint32_t nw = even_dim(width, 320);
    uint32_t nh = even_dim(height, 240);
    uint32_t nfps = clamp_fps(fps);
    uint32_t nbr = clamp_bitrate_kbps(bitrate_kbps);
    bool changed = false;
    AcquireSRWLockExclusive(&sess->cfg_lock);
    if (sess->display_id != display_id || sess->width != nw || sess->height != nh ||
        sess->fps != nfps || sess->bitrate_kbps != nbr) {
        sess->display_id = display_id;
        sess->width = nw;
        sess->height = nh;
        sess->fps = nfps;
        sess->bitrate_kbps = nbr;
        changed = true;
    }
    ReleaseSRWLockExclusive(&sess->cfg_lock);
    if (changed) {
        InterlockedExchange(&sess->dirty_cfg, 1);
    }
    return true;
}

void lr_win_capture_request_keyframe(LRWinCaptureSession *sess) {
    if (!sess) return;
    InterlockedExchange(&sess->force_kf, 1);
}

void lr_win_capture_set_show_cursor(LRWinCaptureSession *sess, bool show) {
    if (!sess) return;
    InterlockedExchange(&sess->show_cursor, show ? 1 : 0);
}

bool lr_win_capture_set_codec(LRWinCaptureSession *sess, bool is_hevc) {
    if (!sess) return false;
    bool changed = false;
    AcquireSRWLockExclusive(&sess->cfg_lock);
    if (sess->is_hevc != is_hevc) {
        sess->is_hevc = is_hevc;
        changed = true;
    }
    ReleaseSRWLockExclusive(&sess->cfg_lock);
    if (changed) {
        InterlockedExchange(&sess->dirty_cfg, 1);
        InterlockedExchange(&sess->force_kf, 1);
    }
    return true;
}

bool lr_win_capture_stop(LRWinCaptureSession *sess) {
    if (!sess) return true;
    InterlockedExchange(&sess->running, 0);
    if (sess->stop_event) SetEvent(sess->stop_event);
    bool joined = true;
    if (sess->thread) {
        DWORD w = WaitForSingleObject(sess->thread, 10000);
        joined = (w == WAIT_OBJECT_0);
        if (joined) {
            CloseHandle(sess->thread);
        }
    }
    if (joined) {
        if (sess->ready_event) CloseHandle(sess->ready_event);
        if (sess->stop_event) CloseHandle(sess->stop_event);
        free(sess);
        lr_mf_release();
    }
    return joined;
}

// ============================================================================
// Media Foundation Hardware / Software Video Decoder (NV12 output)
// ============================================================================

// Event-driven IMFAsyncCallback watcher for async Media Foundation decoder MFTs.
// Avoids Sleep(1) polling loops and strictly never mixes GetEvent with BeginGetEvent.
class WinMfAsyncEventWatcher final : public IMFAsyncCallback {
public:
    WinMfAsyncEventWatcher()
        : ref_count_(1),
          ready_evt_(CreateEventW(nullptr, TRUE, FALSE, nullptr)), // manual-reset
          idle_evt_(CreateEventW(nullptr, TRUE, TRUE, nullptr)),   // manual-reset, initially signaled
          evt_gen_(nullptr),
          pending_ar_(nullptr),
          pending_(false),
          has_ar_(false),
          cancelled_(false),
          invoking_(0) {
        InitializeSRWLock(&lock_);
    }

    bool attach(IMFMediaEventGenerator *evt_gen) {
        if (!ready_evt_ || !idle_evt_ || !evt_gen) return false;
        IMFMediaEventGenerator *old_gen = nullptr;
        IMFAsyncResult *old_ar = nullptr;
        AcquireSRWLockExclusive(&lock_);
        old_gen = evt_gen_;
        old_ar = pending_ar_;
        pending_ar_ = nullptr;
        has_ar_ = false;
        pending_ = false;
        evt_gen->AddRef();
        evt_gen_ = evt_gen;
        cancelled_ = false;
        ResetEvent(ready_evt_);
        SetEvent(idle_evt_);
        ReleaseSRWLockExclusive(&lock_);
        SafeRelease(old_ar);
        SafeRelease(old_gen);
        return true;
    }

    void begin_cancel() {
        IMFMediaEventGenerator *gen = nullptr;
        IMFAsyncResult *ar = nullptr;
        AcquireSRWLockExclusive(&lock_);
        cancelled_ = true;
        if (has_ar_ && pending_ar_) {
            ar = pending_ar_;
            pending_ar_ = nullptr;
            has_ar_ = false;
            if (evt_gen_) {
                gen = evt_gen_;
                gen->AddRef();
            }
        }
        if (ready_evt_) SetEvent(ready_evt_);
        ReleaseSRWLockExclusive(&lock_);
        if (ar && gen) {
            IMFMediaEvent *evt = nullptr;
            if (SUCCEEDED(gen->EndGetEvent(ar, &evt))) {
                SafeRelease(evt);
            }
        }
        SafeRelease(ar);
        SafeRelease(gen);
    }

    void detach_and_wait() {
        begin_cancel();
        if (idle_evt_) {
            WaitForSingleObject(idle_evt_, 200);
        }
        for (int i = 0; i < 200; i++) {
            if (InterlockedCompareExchange(&invoking_, 0, 0) == 0) break;
            Sleep(1);
        }
        IMFMediaEventGenerator *old_gen = nullptr;
        IMFAsyncResult *old_ar = nullptr;
        AcquireSRWLockExclusive(&lock_);
        old_ar = pending_ar_;
        pending_ar_ = nullptr;
        has_ar_ = false;
        pending_ = false;
        old_gen = evt_gen_;
        evt_gen_ = nullptr;
        ReleaseSRWLockExclusive(&lock_);
        SafeRelease(old_ar);
        SafeRelease(old_gen);
    }

    // Fetch the next event using a single BeginGetEvent/EndGetEvent channel on the owner thread.
    // Returns MF_E_NO_EVENTS_AVAILABLE if no event arrives before timeout_ms.
    HRESULT next_event(DWORD timeout_ms, IMFMediaEvent **out_evt) {
        if (!out_evt) return E_POINTER;
        *out_evt = nullptr;

        IMFAsyncResult *ar = nullptr;
        IMFMediaEventGenerator *gen = nullptr;
        bool need_begin = false;

        AcquireSRWLockExclusive(&lock_);
        if (cancelled_ || !evt_gen_) {
            ReleaseSRWLockExclusive(&lock_);
            return MF_E_SHUTDOWN;
        }
        if (has_ar_) {
            ar = pending_ar_;
            pending_ar_ = nullptr;
            has_ar_ = false;
            ResetEvent(ready_evt_);
            gen = evt_gen_;
            gen->AddRef();
            ReleaseSRWLockExclusive(&lock_);
            HRESULT hr = gen->EndGetEvent(ar, out_evt);
            gen->Release();
            SafeRelease(ar);
            return hr;
        }
        if (!pending_) {
            pending_ = true;
            need_begin = true;
            if (idle_evt_) ResetEvent(idle_evt_);
            gen = evt_gen_;
            gen->AddRef();
        }
        ReleaseSRWLockExclusive(&lock_);

        if (need_begin) {
            HRESULT bhr = gen->BeginGetEvent(this, nullptr);
            gen->Release();
            if (FAILED(bhr)) {
                AcquireSRWLockExclusive(&lock_);
                pending_ = false;
                if (idle_evt_) SetEvent(idle_evt_);
                ReleaseSRWLockExclusive(&lock_);
                return bhr;
            }
        }

        DWORD wait_res = WaitForSingleObject(ready_evt_, timeout_ms);
        if (wait_res != WAIT_OBJECT_0) {
            return MF_E_NO_EVENTS_AVAILABLE;
        }

        AcquireSRWLockExclusive(&lock_);
        if (has_ar_ && !cancelled_ && evt_gen_) {
            ar = pending_ar_;
            pending_ar_ = nullptr;
            has_ar_ = false;
            ResetEvent(ready_evt_);
            gen = evt_gen_;
            gen->AddRef();
            ReleaseSRWLockExclusive(&lock_);
            HRESULT hr = gen->EndGetEvent(ar, out_evt);
            gen->Release();
            SafeRelease(ar);
            return hr;
        }
        bool cancelled = cancelled_;
        ReleaseSRWLockExclusive(&lock_);
        return cancelled ? MF_E_SHUTDOWN : MF_E_NO_EVENTS_AVAILABLE;
    }

    // IUnknown
    STDMETHODIMP QueryInterface(REFIID riid, void **ppv) override {
        if (!ppv) return E_POINTER;
        if (riid == __uuidof(IUnknown) || riid == __uuidof(IMFAsyncCallback)) {
            *ppv = static_cast<IMFAsyncCallback *>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }

    STDMETHODIMP_(ULONG) AddRef() override {
        return (ULONG)InterlockedIncrement(&ref_count_);
    }

    STDMETHODIMP_(ULONG) Release() override {
        ULONG c = (ULONG)InterlockedDecrement(&ref_count_);
        if (c == 0) {
            delete this;
        }
        return c;
    }

    // IMFAsyncCallback
    STDMETHODIMP GetParameters(DWORD *, DWORD *) override {
        return E_NOTIMPL;
    }

    STDMETHODIMP Invoke(IMFAsyncResult *ar) override {
        InterlockedIncrement(&invoking_);
        AcquireSRWLockExclusive(&lock_);
        if (!cancelled_ && !has_ar_ && ar) {
            ar->AddRef();
            pending_ar_ = ar;
            has_ar_ = true;
            if (ready_evt_) SetEvent(ready_evt_);
        }
        pending_ = false;
        ReleaseSRWLockExclusive(&lock_);
        InterlockedDecrement(&invoking_);
        if (idle_evt_) SetEvent(idle_evt_);
        return S_OK;
    }

private:
    ~WinMfAsyncEventWatcher() {
        SafeRelease(pending_ar_);
        SafeRelease(evt_gen_);
        if (ready_evt_) {
            CloseHandle(ready_evt_);
            ready_evt_ = nullptr;
        }
        if (idle_evt_) {
            CloseHandle(idle_evt_);
            idle_evt_ = nullptr;
        }
    }

    volatile LONG ref_count_;
    SRWLOCK lock_;
    HANDLE ready_evt_;
    HANDLE idle_evt_;
    IMFMediaEventGenerator *evt_gen_;
    IMFAsyncResult *pending_ar_;
    bool pending_;
    bool has_ar_;
    bool cancelled_;
    volatile LONG invoking_;
};

struct LRWinVideoDecoder {
    SRWLOCK lock;
    LRWinDecodedNv12Cb cb;
    void *ctx;
    bool is_hevc;
    bool is_async;
    bool uses_d3d;
    bool stream_started;
    bool timer_period_set;
    bool com_inited;
    DWORD com_thread_id;

    ID3D11Device *d3d_dev;
    ID3D11DeviceContext *d3d_ctx;
    ID3D11Texture2D *staging;
    uint32_t staging_w;
    uint32_t staging_h;
    IMFDXGIDeviceManager *dxgi_mgr;
    UINT reset_token;

    IMFTransform *mft;
    IMFMediaEventGenerator *evt_gen;
    WinMfAsyncEventWatcher *evt_watcher;
    uint32_t need_input_credits;
    uint32_t coded_w;
    uint32_t coded_h;
    uint32_t out_w;
    uint32_t out_h;
    uint32_t out_stride;
    const char *name;
    char debug_info[256];
    volatile LONG last_emit_path;
    volatile LONG64 last_copy_us;
};

static bool decoder_select_nv12_output(LRWinVideoDecoder *dec) {
    if (!dec || !dec->mft) return false;
    for (DWORD i = 0; ; i++) {
        IMFMediaType *mt = nullptr;
        HRESULT hr = dec->mft->GetOutputAvailableType(0, i, &mt);
        if (hr == MF_E_NO_MORE_TYPES) break;
        if (FAILED(hr) || !mt) continue;

        GUID sub = {};
        if (SUCCEEDED(mt->GetGUID(MF_MT_SUBTYPE, &sub)) && sub == MFVideoFormat_NV12) {
            if (SUCCEEDED(dec->mft->SetOutputType(0, mt, 0))) {
                UINT32 fw = 0, fh = 0;
                if (SUCCEEDED(MFGetAttributeSize(mt, MF_MT_FRAME_SIZE, &fw, &fh)) && fw > 0 && fh > 0) {
                    dec->coded_w = fw;
                    dec->coded_h = fh;
                    dec->out_w = fw;
                    dec->out_h = fh;
                }
                UINT32 raw_stride = 0;
                if (SUCCEEDED(mt->GetUINT32(MF_MT_DEFAULT_STRIDE, &raw_stride))) {
                    INT32 s_signed = (INT32)raw_stride;
                    if (s_signed < 0) s_signed = -s_signed;
                    dec->out_stride = (s_signed > 0) ? (uint32_t)s_signed : dec->coded_w;
                } else {
                    dec->out_stride = dec->coded_w;
                }
                MFVideoArea area = {};
                if (SUCCEEDED(mt->GetBlob(MF_MT_MINIMUM_DISPLAY_APERTURE, (UINT8 *)&area, sizeof(area), nullptr))) {
                    if (area.Area.cx > 0 && area.Area.cy > 0) {
                        uint32_t aw = (uint32_t)area.Area.cx;
                        uint32_t ah = (uint32_t)area.Area.cy;
                        if (dec->coded_w > 0 && aw > dec->coded_w) aw = dec->coded_w;
                        if (dec->coded_h > 0 && ah > dec->coded_h) ah = dec->coded_h;
                        dec->out_w = aw;
                        dec->out_h = ah;
                    }
                }
                SafeRelease(mt);
                return true;
            }
        }
        SafeRelease(mt);
    }
    return false;
}

static void decoder_emit_sample_nv12(LRWinVideoDecoder *dec, IMFSample *sample) {
    if (!dec || !sample || !dec->cb) return;
    LONGLONG hns = 0;
    sample->GetSampleTime(&hns);
    uint64_t pts_us = hns > 0 ? (uint64_t)(hns / 10) : 0;

    IMFMediaBuffer *buf = nullptr;
    if (FAILED(sample->GetBufferByIndex(0, &buf)) || !buf) return;

    // Path 1: D3D11/DXGI hardware surface -> staging copy.
    IMFDXGIBuffer *dxgi_buf = nullptr;
    if (dec->uses_d3d && dec->d3d_dev && dec->d3d_ctx &&
        SUCCEEDED(buf->QueryInterface(__uuidof(IMFDXGIBuffer), (void **)&dxgi_buf)) && dxgi_buf) {
        ID3D11Texture2D *tex = nullptr;
        UINT subres = 0;
        if (SUCCEEDED(dxgi_buf->GetResource(__uuidof(ID3D11Texture2D), (void **)&tex)) && tex) {
            dxgi_buf->GetSubresourceIndex(&subres);
            D3D11_TEXTURE2D_DESC td = {};
            tex->GetDesc(&td);
            if (!dec->staging || dec->staging_w != td.Width || dec->staging_h != td.Height) {
                SafeRelease(dec->staging);
                D3D11_TEXTURE2D_DESC sd = td;
                sd.ArraySize = 1;
                sd.MipLevels = 1;
                sd.BindFlags = 0;
                sd.MiscFlags = 0;
                sd.Usage = D3D11_USAGE_STAGING;
                sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
                if (SUCCEEDED(dec->d3d_dev->CreateTexture2D(&sd, nullptr, &dec->staging))) {
                    dec->staging_w = td.Width;
                    dec->staging_h = td.Height;
                }
            }
            if (dec->staging) {
                uint64_t t_copy0 = lr_win_monotonic_us();
                dec->d3d_ctx->CopySubresourceRegion(dec->staging, 0, 0, 0, 0, tex, subres, nullptr);
                D3D11_MAPPED_SUBRESOURCE map = {};
                if (SUCCEEDED(dec->d3d_ctx->Map(dec->staging, 0, D3D11_MAP_READ, 0, &map))) {
                    uint32_t w = dec->out_w > 0 && dec->out_w <= td.Width ? dec->out_w : td.Width;
                    uint32_t h = dec->out_h > 0 && dec->out_h <= td.Height ? dec->out_h : td.Height;
                    const uint8_t *y_ptr = (const uint8_t *)map.pData;
                    const uint8_t *uv_ptr = y_ptr + (size_t)td.Height * map.RowPitch;
                    dec->cb(dec->ctx, y_ptr, map.RowPitch, uv_ptr, map.RowPitch, w, h, pts_us);
                    dec->d3d_ctx->Unmap(dec->staging, 0);
                }
                InterlockedExchange(&dec->last_emit_path, 1);
                InterlockedExchange64(&dec->last_copy_us, (LONG64)(lr_win_monotonic_us() - t_copy0));
            }
            SafeRelease(tex);
            SafeRelease(dxgi_buf);
            SafeRelease(buf);
            return;
        }
        SafeRelease(dxgi_buf);
    }

    // Path 2: IMF2DBuffer::Lock2D.
    IMF2DBuffer *b2d = nullptr;
    if (SUCCEEDED(buf->QueryInterface(__uuidof(IMF2DBuffer), (void **)&b2d)) && b2d) {
        BYTE *scan0 = nullptr;
        LONG pitch = 0;
        if (SUCCEEDED(b2d->Lock2D(&scan0, &pitch)) && scan0 && pitch > 0) {
            uint64_t t_copy0 = lr_win_monotonic_us();
            uint32_t w = dec->out_w;
            uint32_t h = dec->out_h;
            uint32_t ch = dec->coded_h >= h ? dec->coded_h : h;
            if (w > 0 && h > 0) {
                const uint8_t *uv_ptr = scan0 + (size_t)ch * (uint32_t)pitch;
                dec->cb(dec->ctx, scan0, (uint32_t)pitch, uv_ptr, (uint32_t)pitch, w, h, pts_us);
            }
            b2d->Unlock2D();
            InterlockedExchange(&dec->last_emit_path, 2);
            InterlockedExchange64(&dec->last_copy_us, (LONG64)(lr_win_monotonic_us() - t_copy0));
        }
        SafeRelease(b2d);
        SafeRelease(buf);
        return;
    }

    // Path 3: linear IMFMediaBuffer fallback.
    BYTE *ptr = nullptr;
    DWORD cur_len = 0;
    if (SUCCEEDED(buf->Lock(&ptr, nullptr, &cur_len)) && ptr && dec->out_w > 0 && dec->out_h > 0) {
        uint64_t t_copy0 = lr_win_monotonic_us();
        uint32_t cw = dec->coded_w >= dec->out_w ? dec->coded_w : dec->out_w;
        uint32_t ch = dec->coded_h >= dec->out_h ? dec->coded_h : dec->out_h;
        uint32_t stride = dec->out_stride >= cw ? dec->out_stride : cw;
        size_t min_bytes = (size_t)stride * ((size_t)ch + (((size_t)dec->out_h + 1) / 2));
        if (cur_len >= min_bytes) {
            const uint8_t *uv_ptr = ptr + (size_t)stride * (size_t)ch;
            dec->cb(dec->ctx, ptr, stride, uv_ptr, stride, dec->out_w, dec->out_h, pts_us);
        }
        buf->Unlock();
        InterlockedExchange(&dec->last_emit_path, 3);
        InterlockedExchange64(&dec->last_copy_us, (LONG64)(lr_win_monotonic_us() - t_copy0));
    }
    SafeRelease(buf);
}

static bool decoder_open_one(
    LRWinVideoDecoder *dec,
    IMFActivate *act,
    bool is_hevc,
    bool is_hw,
    int32_t vendor_id
) {
    IMFTransform *mft = nullptr;
    if (FAILED(act->ActivateObject(__uuidof(IMFTransform), (void **)&mft)) || !mft) {
        return false;
    }

    bool is_async = false;
    IMFMediaEventGenerator *evt_gen = nullptr;
    if (!unlock_if_async_mft(mft, &is_async, &evt_gen)) {
        SafeRelease(mft);
        act->ShutdownObject();
        return false;
    }

    bool d3d11_aware = false;
    IMFAttributes *attrs = nullptr;
    if (SUCCEEDED(mft->GetAttributes(&attrs)) && attrs) {
        attrs->SetUINT32(MF_LOW_LATENCY, TRUE);
        UINT32 aware = 0;
        if (SUCCEEDED(attrs->GetUINT32(MF_SA_D3D11_AWARE, &aware)) && aware) {
            d3d11_aware = true;
        }
        SafeRelease(attrs);
    }
    ICodecAPI *codec_api = nullptr;
    if (SUCCEEDED(mft->QueryInterface(__uuidof(ICodecAPI), (void **)&codec_api)) && codec_api) {
        set_codec_api_bool(codec_api, CODECAPI_AVLowLatencyMode, true);
        SafeRelease(codec_api);
    }

    bool uses_d3d = false;
    if ((is_hw || d3d11_aware) && dec->d3d_dev && dec->dxgi_mgr) {
        if (SUCCEEDED(mft->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, (ULONG_PTR)dec->dxgi_mgr))) {
            uses_d3d = true;
        }
    }
    if (uses_d3d && vendor_id == 0 && dec->d3d_dev) {
        IDXGIDevice *dxgi_dev = nullptr;
        if (SUCCEEDED(dec->d3d_dev->QueryInterface(__uuidof(IDXGIDevice), (void **)&dxgi_dev)) && dxgi_dev) {
            IDXGIAdapter *ad = nullptr;
            if (SUCCEEDED(dxgi_dev->GetAdapter(&ad)) && ad) {
                DXGI_ADAPTER_DESC desc = {};
                if (SUCCEEDED(ad->GetDesc(&desc))) {
                    vendor_id = (int32_t)desc.VendorId;
                }
                SafeRelease(ad);
            }
            SafeRelease(dxgi_dev);
        }
    }

    IMFMediaType *in_type = nullptr;
    bool ok = false;
    bool out_selected = false;
    if (SUCCEEDED(MFCreateMediaType(&in_type)) && in_type) {
        in_type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
        in_type->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive);
        // Microsoft Store HEVCVideoExtension requires an initial frame size/rate to advertise NV12 output types.
        MFSetAttributeSize(in_type, MF_MT_FRAME_SIZE, 1920, 1080);
        MFSetAttributeRatio(in_type, MF_MT_FRAME_RATE, 60, 1);
        dec->mft = mft;
        if (is_hevc) {
            in_type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_HEVC_ES);
            if (SUCCEEDED(mft->SetInputType(0, in_type, 0))) {
                ok = true;
                out_selected = decoder_select_nv12_output(dec);
            }
            if (!ok || !out_selected) {
                in_type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_HEVC);
                if (SUCCEEDED(mft->SetInputType(0, in_type, 0))) {
                    ok = true;
                    out_selected = decoder_select_nv12_output(dec);
                }
            }
        } else {
            in_type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_H264);
            if (SUCCEEDED(mft->SetInputType(0, in_type, 0))) {
                ok = true;
                out_selected = decoder_select_nv12_output(dec);
            }
        }
        SafeRelease(in_type);
    }

    if (!ok) {
        dec->mft = nullptr;
        SafeRelease(evt_gen);
        SafeRelease(mft);
        act->ShutdownObject();
        return false;
    }

    dec->evt_gen = evt_gen;
    dec->is_async = is_async;
    dec->uses_d3d = uses_d3d;
    dec->need_input_credits = is_async ? 0 : 1;
    if (is_async && evt_gen) {
        WinMfAsyncEventWatcher *watcher = new (std::nothrow) WinMfAsyncEventWatcher();
        if (watcher && watcher->attach(evt_gen)) {
            dec->evt_watcher = watcher;
        } else if (watcher) {
            watcher->Release();
        }
    }
    if (!out_selected) {
        (void)decoder_select_nv12_output(dec);
    }
    mft->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
    mft->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
    dec->stream_started = true;
    dec->name = codec_label(is_hw || uses_d3d, vendor_id, is_hevc, false);
    {
        bool dummy_hw = false;
        int32_t dummy_vid = 0;
        char friendly[96] = {};
        classify_mft_vendor(act, &dummy_hw, &dummy_vid, friendly);
        char ad_name[96] = "none";
        if (dec->d3d_dev) {
            IDXGIDevice *dxgi_dev = nullptr;
            if (SUCCEEDED(dec->d3d_dev->QueryInterface(__uuidof(IDXGIDevice), (void **)&dxgi_dev)) && dxgi_dev) {
                IDXGIAdapter *ad = nullptr;
                if (SUCCEEDED(dxgi_dev->GetAdapter(&ad)) && ad) {
                    DXGI_ADAPTER_DESC desc = {};
                    if (SUCCEEDED(ad->GetDesc(&desc))) {
                        lr_win_utf16_to_utf8(desc.Description, ad_name, sizeof(ad_name));
                    }
                    SafeRelease(ad);
                }
                SafeRelease(dxgi_dev);
            }
        }
        snprintf(
            dec->debug_info,
            sizeof(dec->debug_info),
            "mft=\"%s\" is_hw=%d uses_d3d=%d is_async=%d vendor=0x%X d3d_adapter=\"%s\"",
            friendly,
            is_hw ? 1 : 0,
            uses_d3d ? 1 : 0,
            is_async ? 1 : 0,
            (unsigned int)vendor_id,
            ad_name
        );
    }
    return true;
}

// For client decode, match the adapter driving the primary display (matching DX12/wgpu and
// avoiding slow headless-iGPU staging readbacks on desktops wired to a discrete GPU).
static bool select_decoder_adapter(int32_t gpu_pref, IDXGIAdapter1 **adapter_out) {
    *adapter_out = nullptr;
    if (gpu_pref == 3) return false;
    if (gpu_pref == 0 || gpu_pref == 1) {
        return select_preferred_adapter(gpu_pref, adapter_out);
    }

    IDXGIFactory1 *factory = nullptr;
    if (FAILED(CreateDXGIFactory1(__uuidof(IDXGIFactory1), (void **)&factory)) || !factory) {
        return false;
    }

    IDXGIAdapter1 *primary_out_ad = nullptr;
    IDXGIAdapter1 *any_out_ad = nullptr;
    for (UINT i = 0; ; i++) {
        IDXGIAdapter1 *ad = nullptr;
        if (factory->EnumAdapters1(i, &ad) == DXGI_ERROR_NOT_FOUND) break;
        if (!ad) continue;
        DXGI_ADAPTER_DESC1 desc = {};
        if (SUCCEEDED(ad->GetDesc1(&desc))) {
            bool is_sw = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) != 0 ||
                         (desc.VendorId == 0x1414 && desc.DeviceId == 0x008C);
            if (!is_sw) {
                for (UINT oi = 0; !primary_out_ad; oi++) {
                    IDXGIOutput *out = nullptr;
                    if (ad->EnumOutputs(oi, &out) == DXGI_ERROR_NOT_FOUND) break;
                    if (!out) continue;
                    if (!any_out_ad) {
                        any_out_ad = ad;
                        any_out_ad->AddRef();
                    }
                    DXGI_OUTPUT_DESC od = {};
                    if (SUCCEEDED(out->GetDesc(&od)) &&
                        od.AttachedToDesktop &&
                        od.DesktopCoordinates.left == 0 &&
                        od.DesktopCoordinates.top == 0 &&
                        od.DesktopCoordinates.right > 0 &&
                        od.DesktopCoordinates.bottom > 0) {
                        primary_out_ad = ad;
                        primary_out_ad->AddRef();
                    }
                    SafeRelease(out);
                }
            }
        }
        SafeRelease(ad);
        if (primary_out_ad) break;
    }
    SafeRelease(factory);

    if (primary_out_ad) {
        SafeRelease(any_out_ad);
        *adapter_out = primary_out_ad;
        return true;
    }
    if (any_out_ad) {
        *adapter_out = any_out_ad;
        return true;
    }
    return select_preferred_adapter(gpu_pref, adapter_out);
}

LRWinVideoDecoder *lr_win_decoder_create_nv12(
    int32_t gpu_pref,
    bool is_hevc,
    LRWinDecodedNv12Cb cb,
    void *ctx
) {
    if (!cb || !lr_mf_acquire()) return nullptr;

    LRWinVideoDecoder *dec = (LRWinVideoDecoder *)calloc(1, sizeof(LRWinVideoDecoder));
    if (!dec) {
        lr_mf_release();
        return nullptr;
    }
    InitializeSRWLock(&dec->lock);
    dec->cb = cb;
    dec->ctx = ctx;
    dec->is_hevc = is_hevc;
    if (timeBeginPeriod(1) == TIMERR_NOERROR) {
        dec->timer_period_set = true;
    }
    dec->com_inited = SUCCEEDED(CoInitializeEx(nullptr, COINIT_MULTITHREADED));
    if (dec->com_inited) {
        dec->com_thread_id = GetCurrentThreadId();
    }

    int32_t d3d_vendor_id = 0;
    if (gpu_pref != 3) {
        IDXGIAdapter1 *ad = nullptr;
        select_decoder_adapter(gpu_pref, &ad);
        if (ad) {
            DXGI_ADAPTER_DESC1 desc = {};
            if (SUCCEEDED(ad->GetDesc1(&desc))) {
                d3d_vendor_id = (int32_t)desc.VendorId;
            }
        }
        if (create_d3d11_device_for_adapter(ad, &dec->d3d_dev, &dec->d3d_ctx)) {
            if (SUCCEEDED(MFCreateDXGIDeviceManager(&dec->reset_token, &dec->dxgi_mgr)) && dec->dxgi_mgr) {
                if (FAILED(dec->dxgi_mgr->ResetDevice(dec->d3d_dev, dec->reset_token))) {
                    SafeRelease(dec->dxgi_mgr);
                }
            }
        }
        SafeRelease(ad);
    }

    UINT32 flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT |
                   MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER;
    if (gpu_pref != 3) flags |= MFT_ENUM_FLAG_HARDWARE;

    bool opened = false;
    const GUID subtypes[2] = {
        is_hevc ? MFVideoFormat_HEVC_ES : MFVideoFormat_H264,
        is_hevc ? MFVideoFormat_HEVC : MFVideoFormat_H264,
    };
    int n_subtypes = is_hevc ? 2 : 1;
    for (int si = 0; si < n_subtypes && !opened; si++) {
        MFT_REGISTER_TYPE_INFO in_info = {};
        in_info.guidMajorType = MFMediaType_Video;
        in_info.guidSubtype = subtypes[si];

        IMFActivate **acts = nullptr;
        UINT32 count = 0;
        if (SUCCEEDED(MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, flags, &in_info, nullptr, &acts, &count)) && count > 0) {
            MftCand cands[32] = {};
            UINT32 nc = sort_mft_candidates(acts, count, gpu_pref, d3d_vendor_id, cands);
            for (UINT32 i = 0; i < nc; i++) {
                if (cands[i].score < 0) continue;
                if (decoder_open_one(dec, acts[cands[i].idx], is_hevc, cands[i].is_hw, cands[i].vendor_id)) {
                    opened = true;
                    break;
                }
            }
            for (UINT32 i = 0; i < count; i++) SafeRelease(acts[i]);
            CoTaskMemFree(acts);
        }
    }

    if (!opened) {
        lr_win_decoder_destroy(dec);
        return nullptr;
    }
    return dec;
}

const char *lr_win_decoder_name(const LRWinVideoDecoder *dec) {
    if (!dec || !dec->name) return "";
    return dec->name;
}

const char *lr_win_decoder_debug_info(const LRWinVideoDecoder *dec) {
    if (!dec) return "";
    return dec->debug_info;
}

uint32_t lr_win_decoder_last_emit_path(const LRWinVideoDecoder *dec) {
    if (!dec) return 0;
    return (uint32_t)InterlockedCompareExchange((volatile LONG *)&dec->last_emit_path, 0, 0);
}

uint64_t lr_win_decoder_last_copy_us(const LRWinVideoDecoder *dec) {
    if (!dec) return 0;
    return (uint64_t)InterlockedCompareExchange64((volatile LONG64 *)&dec->last_copy_us, 0, 0);
}

static void decoder_drain_output(LRWinVideoDecoder *dec) {
    for (int iter = 0; iter < 8; iter++) {
        MFT_OUTPUT_STREAM_INFO info = {};
        if (FAILED(dec->mft->GetOutputStreamInfo(0, &info))) break;
        bool mft_provides = (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES) != 0;

        IMFSample *out_sample = nullptr;
        IMFMediaBuffer *out_buf = nullptr;
        if (!mft_provides) {
            if (FAILED(MFCreateSample(&out_sample)) || !out_sample) break;
            uint32_t cw = dec->coded_w > 0 ? dec->coded_w : dec->out_w;
            uint32_t ch = dec->coded_h > 0 ? dec->coded_h : dec->out_h;
            DWORD sz = info.cbSize > 0 ? info.cbSize : (DWORD)((size_t)cw * (size_t)ch * 3 / 2);
            if (sz < 65536) sz = 65536;
            if (FAILED(MFCreateMemoryBuffer(sz, &out_buf)) || !out_buf) {
                SafeRelease(out_sample);
                break;
            }
            out_sample->AddBuffer(out_buf);
        }

        MFT_OUTPUT_DATA_BUFFER odb = {};
        odb.dwStreamID = 0;
        odb.pSample = out_sample;
        DWORD status = 0;
        HRESULT hr = dec->mft->ProcessOutput(0, 1, &odb, &status);
        SafeRelease(odb.pEvents);

        if (hr == MF_E_TRANSFORM_STREAM_CHANGE) {
            if (!mft_provides) {
                SafeRelease(out_buf);
                SafeRelease(out_sample);
            }
            (void)decoder_select_nv12_output(dec);
            if (dec->is_async) break;
            continue;
        }
        if (hr == MF_E_TRANSFORM_NEED_MORE_INPUT) {
            if (!mft_provides) {
                SafeRelease(out_buf);
                SafeRelease(out_sample);
            }
            break;
        }
        if (SUCCEEDED(hr) && odb.pSample) {
            decoder_emit_sample_nv12(dec, odb.pSample);
        }

        if (mft_provides) SafeRelease(odb.pSample);
        else {
            if (odb.pSample && odb.pSample != out_sample) SafeRelease(odb.pSample);
            SafeRelease(out_buf);
            SafeRelease(out_sample);
        }
        if (dec->is_async) break;
    }
}

static HRESULT decoder_next_async_event(
    LRWinVideoDecoder *dec,
    DWORD timeout_ms,
    IMFMediaEvent **out_evt
) {
    if (dec->evt_watcher) {
        return dec->evt_watcher->next_event(timeout_ms, out_evt);
    }
    return dec->evt_gen->GetEvent(MF_EVENT_FLAG_NO_WAIT, out_evt);
}

static bool decoder_pump_async_events(LRWinVideoDecoder *dec, bool wait_for_input) {
    if (!dec->is_async || !dec->evt_gen) return true;
    uint64_t deadline_us = wait_for_input ? (lr_win_monotonic_us() + 20000ULL) : 0;
    for (int i = 0; i < 32; i++) {
        DWORD wait_ms = 0;
        if (wait_for_input && dec->need_input_credits == 0) {
            uint64_t now_us = lr_win_monotonic_us();
            if (now_us >= deadline_us) break;
            uint64_t rem_ms = (deadline_us - now_us + 999ULL) / 1000ULL;
            wait_ms = (DWORD)(rem_ms > 20ULL ? 20ULL : rem_ms);
        }
        IMFMediaEvent *evt = nullptr;
        HRESULT ehr = decoder_next_async_event(dec, wait_ms, &evt);
        if (ehr == MF_E_NO_EVENTS_AVAILABLE) {
            break;
        }
        if (FAILED(ehr) || !evt) return false;
        MediaEventType met = MEUnknown;
        evt->GetType(&met);
        SafeRelease(evt);
        if (met == METransformNeedInput) {
            dec->need_input_credits++;
            if (wait_for_input && dec->need_input_credits > 0) {
                // Keep draining any already-ready events without blocking.
                wait_for_input = false;
            }
        } else if (met == METransformHaveOutput) {
            decoder_drain_output(dec);
        } else if (met == MEError) {
            return false;
        }
    }
    return true;
}

bool lr_win_decoder_decode_annexb(
    LRWinVideoDecoder *dec,
    const uint8_t *data,
    size_t len,
    uint64_t pts_us
) {
    if (!dec || !dec->mft || !data || len == 0 || len > (64u * 1024u * 1024u)) return false;
    AcquireSRWLockExclusive(&dec->lock);

    if (dec->is_async && dec->evt_gen) {
        if (!decoder_pump_async_events(dec, dec->need_input_credits == 0)) {
            ReleaseSRWLockExclusive(&dec->lock);
            return false;
        }
        if (dec->need_input_credits == 0) {
            ReleaseSRWLockExclusive(&dec->lock);
            return true;
        }
    }

    IMFMediaBuffer *buf = nullptr;
    if (FAILED(MFCreateMemoryBuffer((DWORD)len, &buf)) || !buf) {
        ReleaseSRWLockExclusive(&dec->lock);
        return false;
    }
    BYTE *dst = nullptr;
    if (SUCCEEDED(buf->Lock(&dst, nullptr, nullptr)) && dst) {
        memcpy(dst, data, len);
        buf->Unlock();
        buf->SetCurrentLength((DWORD)len);
    } else {
        SafeRelease(buf);
        ReleaseSRWLockExclusive(&dec->lock);
        return false;
    }

    IMFSample *sample = nullptr;
    if (FAILED(MFCreateSample(&sample)) || !sample) {
        SafeRelease(buf);
        ReleaseSRWLockExclusive(&dec->lock);
        return false;
    }
    sample->AddBuffer(buf);
    sample->SetSampleTime((LONGLONG)pts_us * 10);
    SafeRelease(buf);

    HRESULT hr = dec->mft->ProcessInput(0, sample, 0);
    if (hr == MF_E_TRANSFORM_TYPE_NOT_SET) {
        (void)decoder_select_nv12_output(dec);
        hr = dec->mft->ProcessInput(0, sample, 0);
    }
    if (hr == MF_E_NOTACCEPTING) {
        if (!dec->is_async) {
            // Drain pending output and retry once to clear backpressure.
            decoder_drain_output(dec);
            hr = dec->mft->ProcessInput(0, sample, 0);
        } else if (dec->evt_gen) {
            if (!decoder_pump_async_events(dec, false)) {
                SafeRelease(sample);
                ReleaseSRWLockExclusive(&dec->lock);
                return false;
            }
            if (dec->need_input_credits > 0) {
                hr = dec->mft->ProcessInput(0, sample, 0);
            }
        }
    }
    SafeRelease(sample);

    bool ok = true;
    if (SUCCEEDED(hr)) {
        if (dec->is_async && dec->need_input_credits > 0) dec->need_input_credits--;
        if (!dec->is_async) {
            decoder_drain_output(dec);
        } else if (dec->evt_gen) {
            // Event-driven low-latency wait for async MFT output after submitting input.
            uint64_t deadline_us = lr_win_monotonic_us() + 15000ULL;
            for (int w = 0; w < 16; w++) {
                uint64_t now_us = lr_win_monotonic_us();
                if (now_us >= deadline_us) break;
                uint64_t rem_ms = (deadline_us - now_us + 999ULL) / 1000ULL;
                DWORD wait_ms = (DWORD)(rem_ms > 15ULL ? 15ULL : rem_ms);
                IMFMediaEvent *evt = nullptr;
                HRESULT ehr = decoder_next_async_event(dec, wait_ms, &evt);
                if (ehr == MF_E_NO_EVENTS_AVAILABLE) {
                    break;
                }
                if (FAILED(ehr) || !evt) {
                    ok = false;
                    break;
                }
                MediaEventType met = MEUnknown;
                evt->GetType(&met);
                SafeRelease(evt);
                if (met == METransformNeedInput) {
                    dec->need_input_credits++;
                } else if (met == METransformHaveOutput) {
                    decoder_drain_output(dec);
                    break;
                } else if (met == MEError) {
                    ok = false;
                    break;
                }
            }
        }
    } else {
        ok = (hr == MF_E_NOTACCEPTING);
    }

    ReleaseSRWLockExclusive(&dec->lock);
    return ok;
}

void lr_win_decoder_destroy(LRWinVideoDecoder *dec) {
    if (!dec) return;
    if (dec->mft) {
        if (dec->stream_started) {
            dec->mft->ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            dec->mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            dec->mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
        if (dec->uses_d3d) {
            dec->mft->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
        }
    }
    if (dec->evt_watcher) {
        dec->evt_watcher->begin_cancel();
    }
    shutdown_and_release_mft(dec->mft);
    if (dec->evt_watcher) {
        dec->evt_watcher->detach_and_wait();
        dec->evt_watcher->Release();
        dec->evt_watcher = nullptr;
    }
    SafeRelease(dec->evt_gen);
    SafeRelease(dec->dxgi_mgr);
    SafeRelease(dec->staging);
    SafeRelease(dec->d3d_ctx);
    SafeRelease(dec->d3d_dev);
    if (dec->timer_period_set) {
        timeEndPeriod(1);
        dec->timer_period_set = false;
    }
    // Only uninitialize COM on the exact thread that initialized it.
    if (dec->com_inited && GetCurrentThreadId() == dec->com_thread_id) {
        CoUninitialize();
    }
    free(dec);
    lr_mf_release();
}
