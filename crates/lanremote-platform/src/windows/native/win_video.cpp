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
#include <wchar.h>
#include <math.h>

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

static uint32_t preset_to_quality_vs_speed(int32_t preset) {
    switch (preset) {
        case 0: return 0;   // P1: ultra low latency
        case 1: return 33;  // P2: performance
        case 2: return 66;  // P4: balanced
        case 3: return 100; // P6: quality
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

static int score_mft_candidate(bool is_hw, int32_t vendor_id, int32_t gpu_pref) {
    if (gpu_pref == 3) {
        return is_hw ? -1000 : 100;
    }
    if (!is_hw) return 10;
    if (gpu_pref == 1) {
        // PreferDiscrete: NVIDIA -> AMD -> Intel -> other HW
        if (vendor_id == 0x10DE) return 100;
        if (vendor_id == 0x1002) return 85;
        if (vendor_id == 0x8086) return 70;
        return 60;
    }
    // PreferIntegrated (0) / Auto (2): Intel -> AMD -> NVIDIA -> other HW
    if (vendor_id == 0x8086) return 100;
    if (vendor_id == 0x1002) return 85;
    if (vendor_id == 0x10DE) return 75;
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
    MftCand out[32]
) {
    UINT32 nc = count < 32 ? count : 32;
    for (UINT32 i = 0; i < nc; i++) {
        char friendly[96];
        out[i].idx = i;
        classify_mft_vendor(acts[i], &out[i].is_hw, &out[i].vendor_id, friendly);
        out[i].score = score_mft_candidate(out[i].is_hw, out[i].vendor_id, gpu_pref);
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

static void set_codec_api_u32(ICodecAPI *api, const GUID &guid, uint32_t val) {
    if (!api) return;
    VARIANT v = {};
    v.vt = VT_UI4;
    v.ulVal = val;
    (void)api->SetValue(&guid, &v);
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
    volatile LONG active_hevc;
    const char *volatile encoder_name;

    HANDLE stop_event;
    HANDLE thread;
};

struct WinMfEncoder {
    IMFTransform *mft;
    IMFMediaEventGenerator *evt_gen;
    ICodecAPI *codec_api;
    IMFDXGIDeviceManager *dxgi_mgr;
    UINT dxgi_reset_token;
    bool is_async;
    bool uses_d3d;
    bool is_hevc;
    bool stream_started;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t need_input_credits;
    const char *name;
};

static void mf_encoder_destroy(WinMfEncoder *enc) {
    if (!enc) return;
    if (enc->mft) {
        if (enc->stream_started) {
            enc->mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            enc->mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
        SafeRelease(enc->evt_gen);
        SafeRelease(enc->codec_api);
        shutdown_and_release_mft(enc->mft);
    }
    SafeRelease(enc->dxgi_mgr);
    memset(enc, 0, sizeof(*enc));
}

static bool mf_encoder_open_one(
    WinMfEncoder *enc,
    IMFActivate *act,
    ID3D11Device *d3d_dev,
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
        shutdown_and_release_mft(mft);
        act->ShutdownObject();
        return false;
    }

    IMFDXGIDeviceManager *dxgi_mgr = nullptr;
    UINT reset_token = 0;
    bool uses_d3d = false;
    if (is_hw && d3d_dev) {
        if (SUCCEEDED(MFCreateDXGIDeviceManager(&reset_token, &dxgi_mgr)) && dxgi_mgr) {
            if (SUCCEEDED(dxgi_mgr->ResetDevice(d3d_dev, reset_token))) {
                if (SUCCEEDED(mft->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, (ULONG_PTR)dxgi_mgr))) {
                    uses_d3d = true;
                }
            }
        }
        if (!uses_d3d) {
            SafeRelease(dxgi_mgr);
        }
    }

    ICodecAPI *codec_api = nullptr;
    if (SUCCEEDED(mft->QueryInterface(__uuidof(ICodecAPI), (void **)&codec_api)) && codec_api) {
        set_codec_api_bool(codec_api, CODECAPI_AVLowLatencyMode, true);
        set_codec_api_u32(codec_api, CODECAPI_AVEncMPVDefaultBPictureCount, 0);
        set_codec_api_u32(codec_api, CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_CBR);
        set_codec_api_u32(codec_api, CODECAPI_AVEncCommonMeanBitRate, bitrate_kbps * 1000U);
        set_codec_api_u32(codec_api, CODECAPI_AVEncMPVGOPSize, fps * 2U);
        set_codec_api_u32(codec_api, CODECAPI_AVEncCommonQualityVsSpeed, preset_to_quality_vs_speed(lr_win_nvenc_get_preset()));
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
        if (!is_hevc) {
            out_type->SetUINT32(MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main);
        }

        if (SUCCEEDED(mft->SetOutputType(0, out_type, 0))) {
            IMFMediaType *in_type = nullptr;
            if (SUCCEEDED(MFCreateMediaType(&in_type)) && in_type) {
                in_type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
                in_type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_NV12);
                MFSetAttributeSize(in_type, MF_MT_FRAME_SIZE, w, h);
                MFSetAttributeRatio(in_type, MF_MT_FRAME_RATE, fps, 1);
                MFSetAttributeRatio(in_type, MF_MT_PIXEL_ASPECT_RATIO, 1, 1);
                in_type->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive);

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
        shutdown_and_release_mft(mft);
        act->ShutdownObject();
        return false;
    }

    mft->ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
    mft->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
    mft->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

    enc->mft = mft;
    enc->evt_gen = evt_gen;
    enc->codec_api = codec_api;
    enc->dxgi_mgr = dxgi_mgr;
    enc->dxgi_reset_token = reset_token;
    enc->is_async = is_async;
    enc->uses_d3d = uses_d3d;
    enc->is_hevc = is_hevc;
    enc->stream_started = true;
    enc->width = w;
    enc->height = h;
    enc->fps = fps;
    enc->need_input_credits = is_async ? 0 : 1;
    enc->name = codec_label(is_hw, vendor_id, is_hevc, true);
    return true;
}

static bool mf_encoder_open(
    WinMfEncoder *enc,
    ID3D11Device *d3d_dev,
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
    UINT32 nc = sort_mft_candidates(acts, count, gpu_pref, cands);

    bool ok = false;
    for (UINT32 i = 0; i < nc; i++) {
        if (cands[i].score < 0) continue;
        if (mf_encoder_open_one(
                enc,
                acts[cands[i].idx],
                d3d_dev,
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
                    cb(ctx, ptr, cur_len, enc->width, enc->height, pts_us, is_kf, enc->is_hevc);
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

static bool mf_encoder_pump_async_events(
    WinMfEncoder *enc,
    bool wait_for_input,
    HANDLE stop_event,
    LRWinEncodedPacketCb cb,
    void *ctx
) {
    if (!enc->is_async || !enc->evt_gen) return true;
    int max_iters = wait_for_input ? 200 : 16;
    for (int i = 0; i < max_iters; i++) {
        if (stop_event && WaitForSingleObject(stop_event, 0) == WAIT_OBJECT_0) {
            return false;
        }
        IMFMediaEvent *evt = nullptr;
        HRESULT hr = enc->evt_gen->GetEvent(MF_EVENT_FLAG_NO_WAIT, &evt);
        if (hr == MF_E_NO_EVENTS_AVAILABLE) {
            if (!wait_for_input || enc->need_input_credits > 0) break;
            if (stop_event) {
                if (WaitForSingleObject(stop_event, 1) == WAIT_OBJECT_0) return false;
            } else {
                Sleep(1);
            }
            continue;
        }
        if (FAILED(hr) || !evt) return false;

        MediaEventType met = MEUnknown;
        evt->GetType(&met);
        SafeRelease(evt);

        if (met == METransformNeedInput) {
            enc->need_input_credits++;
            if (wait_for_input) {
                return true;
            }
        } else if (met == METransformHaveOutput) {
            (void)mf_encoder_try_drain_output(enc, cb, ctx);
        } else if (met == MEError) {
            return false;
        }
    }
    return true;
}

static bool mf_encoder_submit_sample(
    WinMfEncoder *enc,
    IMFSample *sample,
    bool force_keyframe,
    HANDLE stop_event,
    LRWinEncodedPacketCb cb,
    void *ctx
) {
    if (!enc || !enc->mft || !sample) return false;

    if (enc->is_async) {
        if (!mf_encoder_pump_async_events(enc, enc->need_input_credits == 0, stop_event, cb, ctx)) {
            return false;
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

    if (enc->is_async) {
        if (enc->need_input_credits > 0) enc->need_input_credits--;
        return mf_encoder_pump_async_events(enc, false, stop_event, cb, ctx);
    }

    for (int i = 0; i < 8; i++) {
        if (mf_encoder_try_drain_output(enc, cb, ctx) == MF_E_TRANSFORM_NEED_MORE_INPUT) {
            break;
        }
    }
    return true;
}

// GPU BGRA -> NV12 converter using D3D11 Video Processor with a 4-slot ring
// so async encoders never read a texture that is being overwritten by the next frame.
static const uint32_t LR_NV12_RING_SIZE = 4;

struct WinGpuVp {
    ID3D11VideoDevice *vdev;
    ID3D11VideoContext *vctx;
    ID3D11VideoProcessorEnumerator *vpenum;
    ID3D11VideoProcessor *vp;
    ID3D11Texture2D *nv12_tex[LR_NV12_RING_SIZE];
    ID3D11VideoProcessorOutputView *out_view[LR_NV12_RING_SIZE];
    uint32_t ring_idx;
    uint32_t src_w, src_h;
    uint32_t dst_w, dst_h;
};

static void gpu_vp_destroy(WinGpuVp *vp) {
    if (!vp) return;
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

    if (FAILED(dev->QueryInterface(__uuidof(ID3D11VideoDevice), (void **)&vp->vdev)) || !vp->vdev) {
        gpu_vp_destroy(vp);
        return false;
    }
    if (FAILED(ctx->QueryInterface(__uuidof(ID3D11VideoContext), (void **)&vp->vctx)) || !vp->vctx) {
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
    if (FAILED(vp->vdev->CreateVideoProcessorEnumerator(&cd, &vp->vpenum)) || !vp->vpenum) {
        gpu_vp_destroy(vp);
        return false;
    }
    if (FAILED(vp->vdev->CreateVideoProcessor(vp->vpenum, 0, &vp->vp)) || !vp->vp) {
        gpu_vp_destroy(vp);
        return false;
    }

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
        if (FAILED(dev->CreateTexture2D(&td, nullptr, &vp->nv12_tex[i])) || !vp->nv12_tex[i]) {
            gpu_vp_destroy(vp);
            return false;
        }
        if (FAILED(vp->vdev->CreateVideoProcessorOutputView(vp->nv12_tex[i], vp->vpenum, &ovd, &vp->out_view[i])) || !vp->out_view[i]) {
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

static ID3D11Texture2D *gpu_vp_convert(WinGpuVp *vp, ID3D11Texture2D *bgra_src) {
    if (!vp || !vp->vp || !bgra_src) return nullptr;
    uint32_t slot = vp->ring_idx % LR_NV12_RING_SIZE;
    vp->ring_idx = (slot + 1) % LR_NV12_RING_SIZE;

    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC ivd = {};
    ivd.FourCC = 0;
    ivd.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
    ivd.Texture2D.MipSlice = 0;
    ID3D11VideoProcessorInputView *in_view = nullptr;
    if (FAILED(vp->vdev->CreateVideoProcessorInputView(bgra_src, vp->vpenum, &ivd, &in_view)) || !in_view) {
        return nullptr;
    }

    RECT src_rc = { 0, 0, (LONG)vp->src_w, (LONG)vp->src_h };
    RECT dst_rc = { 0, 0, (LONG)vp->dst_w, (LONG)vp->dst_h };
    vp->vctx->VideoProcessorSetStreamSourceRect(vp->vp, 0, TRUE, &src_rc);
    vp->vctx->VideoProcessorSetStreamDestRect(vp->vp, 0, TRUE, &dst_rc);
    vp->vctx->VideoProcessorSetOutputTargetRect(vp->vp, TRUE, &dst_rc);

    D3D11_VIDEO_PROCESSOR_STREAM st = {};
    st.Enable = TRUE;
    st.pInputSurface = in_view;
    HRESULT hr = vp->vctx->VideoProcessorBlt(vp->vp, vp->out_view[slot], 0, 1, &st);
    SafeRelease(in_view);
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
    uint64_t pts_us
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
    SafeRelease(buf);
    return sample;
}

static DWORD WINAPI capture_thread_fn(LPVOID param) {
    LRWinCaptureSession *sess = (LRWinCaptureSession *)param;
    HRESULT hr_com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);

    AcquireSRWLockShared(&sess->cfg_lock);
    uint32_t cur_did = sess->display_id;
    uint32_t cur_w = even_dim(sess->width, 320);
    uint32_t cur_h = even_dim(sess->height, 240);
    uint32_t cur_fps = sess->fps > 0 ? sess->fps : 60;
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
    ID3D11Texture2D *nv12_staging = nullptr;
    WinGpuVp vp = {};
    WinMfEncoder enc = {};
    uint32_t src_w = 0, src_h = 0;

    uint8_t *gdi_buf = nullptr;
    size_t gdi_cap = 0;
    uint64_t seen_nvenc_gen = lr_win_nvenc_get_gen();
    uint64_t last_dupl_retry_us = 0;
    uint64_t last_enc_retry_us = 0;
    uint64_t start_us = lr_win_monotonic_us();
    uint64_t next_frame_us = start_us;

    auto init_dxgi = [&](uint32_t did) {
        SafeRelease(dupl);
        SafeRelease(bgra_copy);
        SafeRelease(nv12_staging);
        gpu_vp_destroy(&vp);
        SafeRelease(d3d_ctx);
        SafeRelease(d3d_dev);
        SafeRelease(output1);
        SafeRelease(adapter);
        src_w = 0;
        src_h = 0;

        RECT rc = {};
        if (!find_dxgi_output_for_display(did, &adapter, &output1, &rc)) return false;
        if (!create_d3d11_device_for_adapter(adapter, &d3d_dev, &d3d_ctx)) return false;
        if (FAILED(output1->DuplicateOutput(d3d_dev, &dupl)) || !dupl) return false;
        src_w = (uint32_t)(rc.right - rc.left);
        src_h = (uint32_t)(rc.bottom - rc.top);
        return true;
    };

    auto open_encoder = [&]() {
        mf_encoder_destroy(&enc);
        SafeRelease(nv12_staging);
        bool ok = mf_encoder_open(&enc, d3d_dev, cur_w, cur_h, cur_fps, cur_br, cur_pref, cur_hevc);
        if (!ok && cur_hevc) {
            cur_hevc = false;
            ok = mf_encoder_open(&enc, d3d_dev, cur_w, cur_h, cur_fps, cur_br, cur_pref, false);
        }
        if (ok) {
            AcquireSRWLockExclusive(&sess->cfg_lock);
            sess->is_hevc = enc.is_hevc;
            ReleaseSRWLockExclusive(&sess->cfg_lock);
            InterlockedExchange(&sess->active_hevc, enc.is_hevc ? 1 : 0);
            InterlockedExchangePointer((PVOID volatile *)&sess->encoder_name, (PVOID)enc.name);
        }
        return ok;
    };

    (void)init_dxgi(cur_did);
    (void)open_encoder();

    while (InterlockedCompareExchange(&sess->running, 1, 1) == 1) {
        bool dirty = InterlockedExchange(&sess->dirty_cfg, 0) != 0;
        uint64_t cur_gen = lr_win_nvenc_get_gen();
        bool nvenc_changed = (cur_gen != seen_nvenc_gen);
        if (nvenc_changed) seen_nvenc_gen = cur_gen;

        if (dirty) {
            AcquireSRWLockShared(&sess->cfg_lock);
            uint32_t ndid = sess->display_id;
            cur_w = even_dim(sess->width, 320);
            cur_h = even_dim(sess->height, 240);
            cur_fps = sess->fps > 0 ? sess->fps : 60;
            cur_br = clamp_bitrate_kbps(sess->bitrate_kbps);
            cur_pref = sess->gpu_pref;
            cur_hevc = sess->is_hevc;
            ReleaseSRWLockShared(&sess->cfg_lock);

            if (ndid != cur_did) {
                cur_did = ndid;
                (void)init_dxgi(cur_did);
            }
            (void)open_encoder();
            InterlockedExchange(&sess->force_kf, 1);
            next_frame_us = lr_win_monotonic_us();
        } else if (nvenc_changed) {
            (void)open_encoder();
            InterlockedExchange(&sess->force_kf, 1);
        }

        bool force_kf = InterlockedExchange(&sess->force_kf, 0) != 0;
        bool show_cursor = InterlockedCompareExchange(&sess->show_cursor, 0, 0) != 0;
        uint64_t now_us = lr_win_monotonic_us();
        uint64_t interval_us = 1000000ULL / (cur_fps > 0 ? cur_fps : 60);

        if (!dupl && (now_us - last_dupl_retry_us) >= 2000000ULL) {
            last_dupl_retry_us = now_us;
            if (init_dxgi(cur_did)) {
                (void)open_encoder();
                force_kf = true;
            }
        }
        if (!enc.mft && (now_us - last_enc_retry_us) >= 1000000ULL) {
            last_enc_retry_us = now_us;
            if (d3d_dev && FAILED(d3d_dev->GetDeviceRemovedReason())) {
                (void)init_dxgi(cur_did);
            }
            (void)open_encoder();
            force_kf = true;
        }

        bool encoded = false;
        bool gpu_vp_failed = false;
        if (dupl && enc.mft) {
            IDXGIResource *res = nullptr;
            DXGI_OUTDUPL_FRAME_INFO fi = {};
            DWORD acquire_ms = (DWORD)(interval_us / 1000ULL);
            if (acquire_ms > 8) acquire_ms = 8;
            HRESULT hr = dupl->AcquireNextFrame(acquire_ms, &fi, &res);
            if (FAILED(hr) && hr != DXGI_ERROR_WAIT_TIMEOUT) {
                SafeRelease(res);
                SafeRelease(dupl);
                SafeRelease(bgra_copy);
            } else if (SUCCEEDED(hr)) {
                if (res) {
                    ID3D11Texture2D *tex = nullptr;
                    if (SUCCEEDED(res->QueryInterface(__uuidof(ID3D11Texture2D), (void **)&tex)) && tex) {
                        D3D11_TEXTURE2D_DESC td = {};
                        tex->GetDesc(&td);
                        if (!bgra_copy || src_w != td.Width || src_h != td.Height) {
                            SafeRelease(bgra_copy);
                            src_w = td.Width;
                            src_h = td.Height;
                            D3D11_TEXTURE2D_DESC cd = td;
                            cd.BindFlags = D3D11_BIND_SHADER_RESOURCE;
                            cd.MiscFlags = 0;
                            cd.Usage = D3D11_USAGE_DEFAULT;
                            cd.CPUAccessFlags = 0;
                            d3d_dev->CreateTexture2D(&cd, nullptr, &bgra_copy);
                        }
                        if (bgra_copy) {
                            d3d_ctx->CopyResource(bgra_copy, tex);
                        }
                        SafeRelease(tex);
                    }
                    SafeRelease(res);
                }
                dupl->ReleaseFrame();
            }

            if (bgra_copy && src_w >= 2 && src_h >= 2) {
                bool can_submit = true;
                if (enc.is_async) {
                    (void)mf_encoder_pump_async_events(&enc, false, sess->stop_event, sess->cb, sess->ctx);
                    can_submit = (enc.need_input_credits > 0);
                }
                if (can_submit) {
                    if (gpu_vp_ensure(&vp, d3d_dev, d3d_ctx, src_w, src_h, cur_w, cur_h)) {
                        ID3D11Texture2D *nv12_out = gpu_vp_convert(&vp, bgra_copy);
                        if (nv12_out) {
                            uint64_t pts = lr_win_monotonic_us() - start_us;
                            IMFSample *sample = build_nv12_sample_from_tex(
                                d3d_dev,
                                d3d_ctx,
                                nv12_out,
                                enc.uses_d3d,
                                cur_w,
                                cur_h,
                                pts,
                                &nv12_staging
                            );
                            if (sample) {
                                if (!mf_encoder_submit_sample(&enc, sample, force_kf, sess->stop_event, sess->cb, sess->ctx)) {
                                    if (InterlockedCompareExchange(&sess->running, 1, 1) == 1) {
                                        (void)open_encoder();
                                    }
                                } else {
                                    encoded = true;
                                }
                                SafeRelease(sample);
                            }
                        } else {
                            gpu_vp_failed = true;
                        }
                    } else {
                        gpu_vp_failed = true;
                    }
                }
            }
        }

        // Fall back to GDI BitBlt when DXGI duplication is unavailable, during initial
        // idle desktop, or when GPU color conversion fails.
        if (!encoded && enc.mft && (!dupl || !bgra_copy || gpu_vp_failed)) {
            uint32_t gw = 0, gh = 0;
            if (capture_gdi_bgra(cur_did, show_cursor, &gdi_buf, &gdi_cap, &gw, &gh)) {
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
                    gd.Usage = D3D11_USAGE_DEFAULT;
                    gd.BindFlags = D3D11_BIND_SHADER_RESOURCE;
                    D3D11_SUBRESOURCE_DATA init = {};
                    init.pSysMem = gdi_buf;
                    init.SysMemPitch = gw * 4;
                    ID3D11Texture2D *gdi_tex = nullptr;
                    if (SUCCEEDED(d3d_dev->CreateTexture2D(&gd, &init, &gdi_tex)) && gdi_tex) {
                        if (gpu_vp_ensure(&vp, d3d_dev, d3d_ctx, gw, gh, cur_w, cur_h)) {
                            ID3D11Texture2D *nv12_out = gpu_vp_convert(&vp, gdi_tex);
                            if (nv12_out) {
                                sample = build_nv12_sample_from_tex(
                                    d3d_dev,
                                    d3d_ctx,
                                    nv12_out,
                                    true,
                                    cur_w,
                                    cur_h,
                                    pts,
                                    &nv12_staging
                                );
                            }
                        }
                        SafeRelease(gdi_tex);
                    }
                } else {
                    sample = build_nv12_sample_from_cpu(gdi_buf, gw, gh, gw * 4, cur_w, cur_h, pts);
                }
                if (sample) {
                    if (!mf_encoder_submit_sample(&enc, sample, force_kf, sess->stop_event, sess->cb, sess->ctx)) {
                        if (InterlockedCompareExchange(&sess->running, 1, 1) == 1) {
                            (void)open_encoder();
                        }
                    }
                    SafeRelease(sample);
                }
            }
        }

        next_frame_us += interval_us;
        uint64_t after_us = lr_win_monotonic_us();
        if (after_us + 1000ULL < next_frame_us) {
            DWORD sleep_ms = (DWORD)((next_frame_us - after_us) / 1000ULL);
            if (sleep_ms > 50) sleep_ms = 50;
            WaitForSingleObject(sess->stop_event, sleep_ms);
        } else if (after_us > next_frame_us + interval_us * 2) {
            next_frame_us = after_us;
        }
    }

    free(gdi_buf);
    mf_encoder_destroy(&enc);
    SafeRelease(nv12_staging);
    gpu_vp_destroy(&vp);
    SafeRelease(bgra_copy);
    SafeRelease(dupl);
    SafeRelease(d3d_ctx);
    SafeRelease(d3d_dev);
    SafeRelease(output1);
    SafeRelease(adapter);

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
    sess->fps = fps > 0 ? fps : 60;
    sess->bitrate_kbps = clamp_bitrate_kbps(bitrate_kbps);
    sess->gpu_pref = gpu_pref;
    sess->is_hevc = is_hevc;
    sess->active_hevc = is_hevc ? 1 : 0;
    sess->encoder_name = is_hevc ? "MF H.265" : "MF H.264";

    sess->stop_event = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!sess->stop_event) {
        free(sess);
        lr_mf_release();
        return nullptr;
    }
    sess->thread = CreateThread(nullptr, 0, capture_thread_fn, sess, 0, nullptr);
    if (!sess->thread) {
        CloseHandle(sess->stop_event);
        free(sess);
        lr_mf_release();
        return nullptr;
    }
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
    if (!sess) return false;
    return InterlockedCompareExchange((volatile LONG *)&sess->active_hevc, 0, 0) != 0;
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
    AcquireSRWLockExclusive(&sess->cfg_lock);
    sess->display_id = display_id;
    sess->width = even_dim(width, 320);
    sess->height = even_dim(height, 240);
    sess->fps = fps > 0 ? fps : 60;
    sess->bitrate_kbps = clamp_bitrate_kbps(bitrate_kbps);
    ReleaseSRWLockExclusive(&sess->cfg_lock);
    InterlockedExchange(&sess->dirty_cfg, 1);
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
    AcquireSRWLockExclusive(&sess->cfg_lock);
    sess->is_hevc = is_hevc;
    ReleaseSRWLockExclusive(&sess->cfg_lock);
    InterlockedExchange(&sess->dirty_cfg, 1);
    InterlockedExchange(&sess->force_kf, 1);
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
        if (sess->stop_event) CloseHandle(sess->stop_event);
        free(sess);
        lr_mf_release();
    }
    return joined;
}

// ============================================================================
// Media Foundation Hardware / Software Video Decoder (NV12 output)
// ============================================================================

struct LRWinVideoDecoder {
    SRWLOCK lock;
    LRWinDecodedNv12Cb cb;
    void *ctx;
    bool is_hevc;
    bool is_async;
    bool uses_d3d;
    bool stream_started;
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
    uint32_t need_input_credits;
    uint32_t coded_w;
    uint32_t coded_h;
    uint32_t out_w;
    uint32_t out_h;
    uint32_t out_stride;
    const char *name;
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
            uint32_t w = dec->out_w;
            uint32_t h = dec->out_h;
            uint32_t ch = dec->coded_h >= h ? dec->coded_h : h;
            if (w > 0 && h > 0) {
                const uint8_t *uv_ptr = scan0 + (size_t)ch * (uint32_t)pitch;
                dec->cb(dec->ctx, scan0, (uint32_t)pitch, uv_ptr, (uint32_t)pitch, w, h, pts_us);
            }
            b2d->Unlock2D();
        }
        SafeRelease(b2d);
        SafeRelease(buf);
        return;
    }

    // Path 3: linear IMFMediaBuffer fallback.
    BYTE *ptr = nullptr;
    DWORD cur_len = 0;
    if (SUCCEEDED(buf->Lock(&ptr, nullptr, &cur_len)) && ptr && dec->out_w > 0 && dec->out_h > 0) {
        uint32_t cw = dec->coded_w >= dec->out_w ? dec->coded_w : dec->out_w;
        uint32_t ch = dec->coded_h >= dec->out_h ? dec->coded_h : dec->out_h;
        uint32_t stride = dec->out_stride >= cw ? dec->out_stride : cw;
        size_t min_bytes = (size_t)stride * ((size_t)ch + (((size_t)dec->out_h + 1) / 2));
        if (cur_len >= min_bytes) {
            const uint8_t *uv_ptr = ptr + (size_t)stride * (size_t)ch;
            dec->cb(dec->ctx, ptr, stride, uv_ptr, stride, dec->out_w, dec->out_h, pts_us);
        }
        buf->Unlock();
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
        shutdown_and_release_mft(mft);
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
    if (SUCCEEDED(MFCreateMediaType(&in_type)) && in_type) {
        in_type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
        in_type->SetGUID(MF_MT_SUBTYPE, is_hevc ? MFVideoFormat_HEVC : MFVideoFormat_H264);
        in_type->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive);
        if (SUCCEEDED(mft->SetInputType(0, in_type, 0))) {
            ok = true;
        }
        SafeRelease(in_type);
    }

    if (!ok) {
        SafeRelease(evt_gen);
        shutdown_and_release_mft(mft);
        act->ShutdownObject();
        return false;
    }

    dec->mft = mft;
    dec->evt_gen = evt_gen;
    dec->is_async = is_async;
    dec->uses_d3d = uses_d3d;
    dec->need_input_credits = is_async ? 0 : 1;
    (void)decoder_select_nv12_output(dec);
    mft->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
    mft->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
    dec->stream_started = true;
    dec->name = codec_label(is_hw || uses_d3d, vendor_id, is_hevc, false);
    return true;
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
    dec->com_inited = SUCCEEDED(CoInitializeEx(nullptr, COINIT_MULTITHREADED));
    if (dec->com_inited) {
        dec->com_thread_id = GetCurrentThreadId();
    }

    if (gpu_pref != 3) {
        IDXGIAdapter1 *ad = nullptr;
        select_preferred_adapter(gpu_pref, &ad);
        if (create_d3d11_device_for_adapter(ad, &dec->d3d_dev, &dec->d3d_ctx)) {
            if (SUCCEEDED(MFCreateDXGIDeviceManager(&dec->reset_token, &dec->dxgi_mgr)) && dec->dxgi_mgr) {
                if (FAILED(dec->dxgi_mgr->ResetDevice(dec->d3d_dev, dec->reset_token))) {
                    SafeRelease(dec->dxgi_mgr);
                }
            }
        }
        SafeRelease(ad);
    }

    MFT_REGISTER_TYPE_INFO in_info = {};
    in_info.guidMajorType = MFMediaType_Video;
    in_info.guidSubtype = is_hevc ? MFVideoFormat_HEVC : MFVideoFormat_H264;

    UINT32 flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
    if (gpu_pref != 3) flags |= MFT_ENUM_FLAG_HARDWARE;

    IMFActivate **acts = nullptr;
    UINT32 count = 0;
    bool opened = false;
    if (SUCCEEDED(MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, flags, &in_info, nullptr, &acts, &count)) && count > 0) {
        MftCand cands[32] = {};
        UINT32 nc = sort_mft_candidates(acts, count, gpu_pref, cands);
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

static bool decoder_pump_async_events(LRWinVideoDecoder *dec, bool wait_for_input) {
    if (!dec->is_async || !dec->evt_gen) return true;
    int max_iters = wait_for_input ? 200 : 16;
    for (int i = 0; i < max_iters; i++) {
        IMFMediaEvent *evt = nullptr;
        HRESULT ehr = dec->evt_gen->GetEvent(MF_EVENT_FLAG_NO_WAIT, &evt);
        if (ehr == MF_E_NO_EVENTS_AVAILABLE) {
            if (!wait_for_input || dec->need_input_credits > 0) break;
            Sleep(1);
            continue;
        }
        if (FAILED(ehr) || !evt) return false;
        MediaEventType met = MEUnknown;
        evt->GetType(&met);
        SafeRelease(evt);
        if (met == METransformNeedInput) {
            dec->need_input_credits++;
            if (wait_for_input && dec->need_input_credits > 0) break;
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
            // Briefly wait for low-latency async MFT output after submitting input.
            for (int w = 0; w < 6; w++) {
                IMFMediaEvent *evt = nullptr;
                HRESULT ehr = dec->evt_gen->GetEvent(MF_EVENT_FLAG_NO_WAIT, &evt);
                if (ehr == MF_E_NO_EVENTS_AVAILABLE) {
                    Sleep(1);
                    continue;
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
    if (dec->mft && dec->stream_started) {
        dec->mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
        dec->mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
    }
    SafeRelease(dec->evt_gen);
    shutdown_and_release_mft(dec->mft);
    SafeRelease(dec->dxgi_mgr);
    SafeRelease(dec->staging);
    SafeRelease(dec->d3d_ctx);
    SafeRelease(dec->d3d_dev);
    // Only uninitialize COM on the exact thread that initialized it.
    if (dec->com_inited && GetCurrentThreadId() == dec->com_thread_id) {
        CoUninitialize();
    }
    free(dec);
    lr_mf_release();
}
