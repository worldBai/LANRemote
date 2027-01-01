#define _GNU_SOURCE
#include "linux_internal.h"

// ============================================================================
// H.264 Encoder (iGPU VA-API / QSV -> dGPU NVENC -> dGPU VA-API -> libx264)
// ============================================================================

bool lr_linux_priv_packet_has_sps(const uint8_t *data, size_t len, bool is_hevc) {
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

void lr_linux_priv_apply_nvenc_preset_opts(AVDictionary **opts, bool is_hevc_enc, int32_t preset_tier) {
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
    int32_t preset_tier = __atomic_load_n(&lr_linux_priv_nvenc_preset, __ATOMIC_SEQ_CST);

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
            lr_linux_priv_apply_nvenc_preset_opts(&opts, is_hevc_enc, use_preset);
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
    int32_t va_tier = __atomic_load_n(&lr_linux_priv_nvenc_preset, __ATOMIC_SEQ_CST);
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
    int32_t qsv_tier = __atomic_load_n(&lr_linux_priv_nvenc_preset, __ATOMIC_SEQ_CST);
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
    return lr_linux_priv_h264_encoder_create_ex(width, height, fps, bitrate_kbps, gpu_pref, false, is_hevc, cb, ctx);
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
            !lr_linux_priv_packet_has_sps(out_ptr, out_len, enc->is_hevc)) {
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
    g_cuda_dec_fn.cuCtxPushCurrent = lr_linux_priv_dl_sym_either(g_cuda_dec_fn.h_cuda, "cuCtxPushCurrent_v2", "cuCtxPushCurrent");
    g_cuda_dec_fn.cuCtxPopCurrent = lr_linux_priv_dl_sym_either(g_cuda_dec_fn.h_cuda, "cuCtxPopCurrent_v2", "cuCtxPopCurrent");
    g_cuda_dec_fn.cuMemAllocHost = lr_linux_priv_dl_sym_either(g_cuda_dec_fn.h_cuda, "cuMemAllocHost_v2", "cuMemAllocHost");
    g_cuda_dec_fn.cuMemFreeHost = dlsym(g_cuda_dec_fn.h_cuda, "cuMemFreeHost");
    g_cuda_dec_fn.cuMemcpy2D = lr_linux_priv_dl_sym_either(g_cuda_dec_fn.h_cuda, "cuMemcpy2D_v2", "cuMemcpy2D");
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

