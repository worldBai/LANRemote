#import "macos_internal.h"

#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#import <VideoToolbox/VideoToolbox.h>
#if defined(__aarch64__)
#import <arm_neon.h>
#endif

// ============================================================================
// VideoToolbox Hardware H.264 Encoder (Annex-B output)
// ============================================================================

struct LRH264Encoder {
    VTCompressionSessionRef session;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t bitrate_kbps;
    int32_t gpu_pref;
    bool is_hevc;
    LREncodedPacketCb cb;
    void *ctx;
    pthread_mutex_t lock;
    bool force_next_keyframe;
    uint64_t seen_preset_gen;
    uint8_t *annexb_buf;
    size_t annexb_cap;
};

static volatile int32_t g_macos_enc_preset = 0; // 0=ULL, 1=Performance, 2=Balanced, 3=Quality
static volatile uint64_t g_macos_enc_cfg_gen = 0;

void lr_macos_encoder_set_preset(int32_t preset) {
    int32_t norm = (preset < 0 || preset > 3) ? 0 : preset;
    int32_t prev = __atomic_exchange_n(&g_macos_enc_preset, norm, __ATOMIC_SEQ_CST);
    if (prev != norm) {
        __atomic_fetch_add(&g_macos_enc_cfg_gen, 1, __ATOMIC_SEQ_CST);
    }
}

static uint64_t select_metal_gpu_registry_id(int32_t gpu_pref, bool *out_found) {
    if (out_found) *out_found = false;
    if (gpu_pref == 3) return 0;
    @autoreleasepool {
        NSArray<id<MTLDevice>> *devs = MTLCopyAllDevices();
        if (devs.count <= 1) return 0; // Single GPU / Apple Silicon Media Engine
        id<MTLDevice> chosen = nil;
        if (gpu_pref == 0 || gpu_pref == 2) {
            for (id<MTLDevice> d in devs) {
                if (d.isLowPower) {
                    chosen = d;
                    break;
                }
            }
        } else if (gpu_pref == 1) {
            for (id<MTLDevice> d in devs) {
                if (!d.isLowPower) {
                    chosen = d;
                    break;
                }
            }
        }
        if (chosen) {
            if (out_found) *out_found = true;
            return chosen.registryID;
        }
    }
    return 0;
}

static bool lr_buf_append(uint8_t **buf, size_t *cap, size_t *len, const void *src, size_t n) {
    if (n == 0) return true;
    if (*len + n > *cap) {
        size_t new_cap = *cap ? *cap : 65536;
        while (new_cap < *len + n) {
            new_cap *= 2;
        }
        uint8_t *nb = (uint8_t *)realloc(*buf, new_cap);
        if (!nb) return false;
        *buf = nb;
        *cap = new_cap;
    }
    memcpy(*buf + *len, src, n);
    *len += n;
    return true;
}

static bool lr_buf_append_sc(uint8_t **buf, size_t *cap, size_t *len) {
    static const uint8_t sc[4] = {0x00, 0x00, 0x00, 0x01};
    return lr_buf_append(buf, cap, len, sc, 4);
}

static inline uint64_t cmtime_to_pts_us(CMTime pts) {
    if (!CMTIME_IS_NUMERIC(pts)) {
        return 0;
    }
    CMTime scaled = CMTimeConvertScale(pts, 1000000, kCMTimeRoundingMethod_Default);
    return (scaled.value > 0) ? (uint64_t)scaled.value : 0;
}

static void vt_encode_output_cb(
    void *outputCallbackRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTEncodeInfoFlags infoFlags,
    CMSampleBufferRef sampleBuffer
) {
    (void)sourceFrameRefCon;
    (void)infoFlags;
    if (status != noErr || !sampleBuffer || !CMSampleBufferDataIsReady(sampleBuffer)) {
        return;
    }
    LRH264Encoder *enc = (LRH264Encoder *)outputCallbackRefCon;
    if (!enc || !enc->cb) return;

    @autoreleasepool {
        // Per CoreMedia docs, absent attachments or absent NotSync key indicates a sync (key) frame.
        bool is_keyframe = true;
        CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
        if (attachments && CFArrayGetCount(attachments) > 0) {
            CFDictionaryRef dict = (CFDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
            CFBooleanRef not_sync = NULL;
            if (CFDictionaryGetValueIfPresent(dict, kCMSampleAttachmentKey_NotSync, (const void **)&not_sync)
                && not_sync && CFBooleanGetValue(not_sync)) {
                is_keyframe = false;
            }
        }

        // Derive emitted resolution and codec from the sample buffer's format description
        // so flushed frames during resize/codec switch never carry stale metadata.
        CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sampleBuffer);
        bool sample_is_hevc = enc->is_hevc;
        uint32_t sample_w = enc->width;
        uint32_t sample_h = enc->height;
        if (fmt) {
            sample_is_hevc = (CMFormatDescriptionGetMediaSubType(fmt) == kCMVideoCodecType_HEVC);
            CMVideoDimensions dims = CMVideoFormatDescriptionGetDimensions(fmt);
            if (dims.width > 0 && dims.height > 0) {
                sample_w = (uint32_t)dims.width;
                sample_h = (uint32_t)dims.height;
            }
        }

        size_t annexb_len = 0;

        if (is_keyframe && fmt) {
            if (sample_is_hevc) {
                for (size_t idx = 0; idx < 3; idx++) {
                    size_t ps_size = 0, ps_count = 0;
                    const uint8_t *ps_ptr = NULL;
                    if (CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                            fmt, idx, &ps_ptr, &ps_size, &ps_count, NULL) == noErr && ps_ptr) {
                        if (!lr_buf_append_sc(&enc->annexb_buf, &enc->annexb_cap, &annexb_len) ||
                            !lr_buf_append(&enc->annexb_buf, &enc->annexb_cap, &annexb_len, ps_ptr, ps_size)) {
                            return;
                        }
                    }
                }
            } else {
                size_t sps_size = 0, sps_count = 0;
                const uint8_t *sps_ptr = NULL;
                if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt, 0, &sps_ptr, &sps_size, &sps_count, NULL) == noErr && sps_ptr) {
                    if (!lr_buf_append_sc(&enc->annexb_buf, &enc->annexb_cap, &annexb_len) ||
                        !lr_buf_append(&enc->annexb_buf, &enc->annexb_cap, &annexb_len, sps_ptr, sps_size)) {
                        return;
                    }
                }
                size_t pps_size = 0, pps_count = 0;
                const uint8_t *pps_ptr = NULL;
                if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt, 1, &pps_ptr, &pps_size, &pps_count, NULL) == noErr && pps_ptr) {
                    if (!lr_buf_append_sc(&enc->annexb_buf, &enc->annexb_cap, &annexb_len) ||
                        !lr_buf_append(&enc->annexb_buf, &enc->annexb_cap, &annexb_len, pps_ptr, pps_size)) {
                        return;
                    }
                }
            }
        }

        CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sampleBuffer);
        if (!block) return;

        size_t len_at_offset = 0;
        size_t total_len = 0;
        char *data_ptr = NULL;
        if (CMBlockBufferGetDataPointer(block, 0, &len_at_offset, &total_len, &data_ptr) != kCMBlockBufferNoErr
            || total_len == 0) {
            return;
        }
        uint8_t *contig_buf = NULL;
        const uint8_t *src_bytes = (const uint8_t *)data_ptr;
        if (len_at_offset < total_len) {
            contig_buf = (uint8_t *)malloc(total_len);
            if (!contig_buf) return;
            if (CMBlockBufferCopyDataBytes(block, 0, total_len, contig_buf) != kCMBlockBufferNoErr) {
                free(contig_buf);
                return;
            }
            src_bytes = contig_buf;
        }

        size_t offset = 0;
        while (offset + 4 <= total_len) {
            uint32_t nalu_len_be = 0;
            memcpy(&nalu_len_be, src_bytes + offset, 4);
            uint32_t nalu_len = CFSwapInt32BigToHost(nalu_len_be);
            offset += 4;
            if (nalu_len > total_len - offset) break;
            if (!lr_buf_append_sc(&enc->annexb_buf, &enc->annexb_cap, &annexb_len) ||
                !lr_buf_append(&enc->annexb_buf, &enc->annexb_cap, &annexb_len, src_bytes + offset, nalu_len)) {
                if (contig_buf) free(contig_buf);
                return;
            }
            offset += nalu_len;
        }
        if (contig_buf) free(contig_buf);

        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer);
        uint64_t pts_us = cmtime_to_pts_us(pts);

        enc->cb(
            enc->ctx,
            enc->annexb_buf,
            annexb_len,
            sample_w,
            sample_h,
            pts_us,
            is_keyframe,
            sample_is_hevc
        );
    }
}

static void apply_vt_bitrate_limits(VTCompressionSessionRef session, uint32_t bitrate_kbps, int32_t preset) {
    if (!session || bitrate_kbps == 0) return;
    @autoreleasepool {
        int64_t bitrate_bps = (int64_t)bitrate_kbps * 1000LL;
        if (bitrate_bps > 200000000LL) bitrate_bps = 200000000LL;
        CFNumberRef br_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt64Type, &bitrate_bps);
        VTSessionSetProperty(session, kVTCompressionPropertyKey_AverageBitRate, br_num);
        CFRelease(br_num);

        // Scale 0.5s peak headroom by preset: 1.25x / 1.50x / 1.75x / 2.00x average.
        int64_t peak_num = 5LL;
        switch (preset) {
            case 1: peak_num = 6LL; break;
            case 2: peak_num = 7LL; break;
            case 3: peak_num = 8LL; break;
            default: peak_num = 5LL; break;
        }
        int64_t peak_bytes_half_sec = (bitrate_bps / 8LL) * peak_num / 8LL;
        if (peak_bytes_half_sec < 65536LL) peak_bytes_half_sec = 65536LL;
        NSArray *limits = @[@(peak_bytes_half_sec), @(0.5)];
        VTSessionSetProperty(
            session,
            kVTCompressionPropertyKey_DataRateLimits,
            (__bridge CFArrayRef)limits
        );
    }
}

static void apply_vt_preset_props(VTCompressionSessionRef session, uint32_t bitrate_kbps, int32_t preset) {
    if (!session) return;
    @autoreleasepool {
        if (@available(macOS 11.0, *)) {
            CFBooleanRef prioritize_speed = (preset <= 1) ? kCFBooleanTrue : kCFBooleanFalse;
            VTSessionSetProperty(
                session,
                kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                prioritize_speed
            );
        }
        if (preset == 2 || preset == 3) {
            float q = (preset == 3) ? 0.88f : 0.72f;
            CFNumberRef q_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberFloatType, &q);
            VTSessionSetProperty(session, kVTCompressionPropertyKey_Quality, q_num);
            CFRelease(q_num);
        }
        apply_vt_bitrate_limits(session, bitrate_kbps, preset);
    }
}

static bool configure_vt_session(LRH264Encoder *enc) {
    @autoreleasepool {
        if (enc->session) {
            VTCompressionSessionCompleteFrames(enc->session, kCMTimeInvalid);
            VTCompressionSessionInvalidate(enc->session);
            CFRelease(enc->session);
            enc->session = NULL;
        }

        NSMutableDictionary *spec = [NSMutableDictionary dictionary];
        if (enc->gpu_pref == 3) {
            spec[(__bridge NSString *)kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder] = @NO;
        } else {
            spec[(__bridge NSString *)kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder] = @YES;
            bool has_gpu = false;
            uint64_t reg_id = select_metal_gpu_registry_id(enc->gpu_pref, &has_gpu);
            if (has_gpu) {
                if (@available(macOS 10.14, *)) {
                    spec[(__bridge NSString *)kVTVideoEncoderSpecification_RequiredEncoderGPURegistryID] = @(reg_id);
                }
            }
        }
        CMVideoCodecType vt_codec = enc->is_hevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264;
        OSStatus status = VTCompressionSessionCreate(
            kCFAllocatorDefault,
            (int32_t)enc->width,
            (int32_t)enc->height,
            vt_codec,
            (__bridge CFDictionaryRef)spec,
            NULL,
            NULL,
            vt_encode_output_cb,
            enc,
            &enc->session
        );
        if (status != noErr || !enc->session) {
            // Fallback without strict hardware spec dictionary
            status = VTCompressionSessionCreate(
                kCFAllocatorDefault,
                (int32_t)enc->width,
                (int32_t)enc->height,
                vt_codec,
                NULL,
                NULL,
                NULL,
                vt_encode_output_cb,
                enc,
                &enc->session
            );
        }
        if ((status != noErr || !enc->session) && enc->is_hevc) {
            // Final fallback to H.264 if HEVC is unavailable on this hardware.
            enc->is_hevc = false;
            vt_codec = kCMVideoCodecType_H264;
            status = VTCompressionSessionCreate(
                kCFAllocatorDefault,
                (int32_t)enc->width,
                (int32_t)enc->height,
                vt_codec,
                NULL,
                NULL,
                NULL,
                vt_encode_output_cb,
                enc,
                &enc->session
            );
        }
        if (status != noErr || !enc->session) {
            return false;
        }

        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
        int32_t zero_delay = 0;
        CFNumberRef zero_delay_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &zero_delay);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxFrameDelayCount, zero_delay_num);
        CFRelease(zero_delay_num);
        if (@available(macOS 11.0, *)) {
            VTSessionSetProperty(
                enc->session,
                kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                kCFBooleanTrue
            );
        }
        VTSessionSetProperty(
            enc->session,
            kVTCompressionPropertyKey_ProfileLevel,
            enc->is_hevc ? kVTProfileLevel_HEVC_Main_AutoLevel : kVTProfileLevel_H264_High_AutoLevel
        );
        if (!enc->is_hevc) {
            VTSessionSetProperty(
                enc->session,
                kVTCompressionPropertyKey_H264EntropyMode,
                kVTH264EntropyMode_CABAC
            );
        }
        VTSessionSetProperty(
            enc->session,
            kVTCompressionPropertyKey_ColorPrimaries,
            kCVImageBufferColorPrimaries_ITU_R_709_2
        );
        VTSessionSetProperty(
            enc->session,
            kVTCompressionPropertyKey_TransferFunction,
            kCVImageBufferTransferFunction_ITU_R_709_2
        );
        VTSessionSetProperty(
            enc->session,
            kVTCompressionPropertyKey_YCbCrMatrix,
            kCVImageBufferYCbCrMatrix_ITU_R_709_2
        );
        int32_t max_gop = (int32_t)(enc->fps * 5);
        CFNumberRef gop_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &max_gop);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxKeyFrameInterval, gop_num);
        CFRelease(gop_num);
        double max_gop_dur = 5.0;
        CFNumberRef gop_dur_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberDoubleType, &max_gop_dur);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, gop_dur_num);
        CFRelease(gop_dur_num);

        int32_t preset = __atomic_load_n(&g_macos_enc_preset, __ATOMIC_SEQ_CST);
        enc->seen_preset_gen = __atomic_load_n(&g_macos_enc_cfg_gen, __ATOMIC_SEQ_CST);
        apply_vt_preset_props(enc->session, enc->bitrate_kbps, preset);

        int32_t fps_val = (int32_t)enc->fps;
        CFNumberRef fps_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &fps_val);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_ExpectedFrameRate, fps_num);
        CFRelease(fps_num);

        VTCompressionSessionPrepareToEncodeFrames(enc->session);
        enc->force_next_keyframe = true;
        return true;
    }
}

LRH264Encoder *lr_h264_encoder_create(
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool is_hevc,
    LREncodedPacketCb cb,
    void *ctx
) {
    LRH264Encoder *enc = (LRH264Encoder *)calloc(1, sizeof(LRH264Encoder));
    if (!enc) return NULL;
    enc->width = width & ~1u;
    enc->height = height & ~1u;
    enc->fps = fps > 0 ? fps : 60;
    enc->bitrate_kbps = bitrate_kbps > 0 ? bitrate_kbps : 12000;
    enc->gpu_pref = gpu_pref;
    enc->is_hevc = is_hevc;
    enc->cb = cb;
    enc->ctx = ctx;
    pthread_mutex_init(&enc->lock, NULL);

    if (!configure_vt_session(enc)) {
        pthread_mutex_destroy(&enc->lock);
        free(enc);
        return NULL;
    }
    return enc;
}

bool lr_macos_priv_encode_pixel_buffer(
    LRH264Encoder *enc,
    CVPixelBufferRef pb,
    uint64_t pts_us,
    bool force_keyframe
) {
    if (!enc || !pb) return false;
    @autoreleasepool {
        pthread_mutex_lock(&enc->lock);
        uint32_t pw = (uint32_t)CVPixelBufferGetWidth(pb) & ~1u;
        uint32_t ph = (uint32_t)CVPixelBufferGetHeight(pb) & ~1u;
        if (pw != enc->width || ph != enc->height || !enc->session) {
            if (enc->session) {
                // Flush & tear down the old session before updating dimensions.
                VTCompressionSessionCompleteFrames(enc->session, kCMTimeInvalid);
                VTCompressionSessionInvalidate(enc->session);
                CFRelease(enc->session);
                enc->session = NULL;
            }
            enc->width = pw;
            enc->height = ph;
            if (!configure_vt_session(enc)) {
                pthread_mutex_unlock(&enc->lock);
                return false;
            }
        }

        uint64_t cur_preset_gen = __atomic_load_n(&g_macos_enc_cfg_gen, __ATOMIC_SEQ_CST);
        if (cur_preset_gen != enc->seen_preset_gen) {
            enc->seen_preset_gen = cur_preset_gen;
            int32_t cur_preset = __atomic_load_n(&g_macos_enc_preset, __ATOMIC_SEQ_CST);
            apply_vt_preset_props(enc->session, enc->bitrate_kbps, cur_preset);
        }

        NSDictionary *frame_props = nil;
        if (force_keyframe || enc->force_next_keyframe) {
            frame_props = @{
                (__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame: @YES
            };
            enc->force_next_keyframe = false;
        }

        CMTime pts = CMTimeMake((int64_t)pts_us, 1000000);
        CMTime dur = CMTimeMake(1, (int32_t)enc->fps);
        VTEncodeInfoFlags flags = 0;
        OSStatus st = VTCompressionSessionEncodeFrame(
            enc->session,
            pb,
            pts,
            dur,
            (__bridge CFDictionaryRef)frame_props,
            NULL,
            &flags
        );
        pthread_mutex_unlock(&enc->lock);
        return (st == noErr);
    }
}

bool lr_h264_encoder_encode_bgra(
    LRH264Encoder *enc,
    const uint8_t *bgra,
    uint32_t width,
    uint32_t height,
    uint32_t stride,
    uint64_t pts_us,
    bool force_keyframe
) {
    if (!enc || !bgra || width < 2 || height < 2) return false;
    size_t copy_bytes = (size_t)width * 4;
    if ((size_t)stride < copy_bytes) return false;
    @autoreleasepool {
        CVPixelBufferRef pb = NULL;
        NSDictionary *attrs = @{
            (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{}
        };
        CVReturn cr = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_32BGRA,
            (__bridge CFDictionaryRef)attrs,
            &pb
        );
        if (cr != kCVReturnSuccess || !pb) return false;

        if (CVPixelBufferLockBaseAddress(pb, 0) != kCVReturnSuccess) {
            CVPixelBufferRelease(pb);
            return false;
        }
        uint8_t *dst = (uint8_t *)CVPixelBufferGetBaseAddress(pb);
        size_t dst_stride = CVPixelBufferGetBytesPerRow(pb);
        if (!dst || dst_stride < copy_bytes) {
            CVPixelBufferUnlockBaseAddress(pb, 0);
            CVPixelBufferRelease(pb);
            return false;
        }
        for (uint32_t y = 0; y < height; y++) {
            memcpy(dst + (size_t)y * dst_stride, bgra + (size_t)y * stride, copy_bytes);
        }
        CVPixelBufferUnlockBaseAddress(pb, 0);

        bool ok = lr_macos_priv_encode_pixel_buffer(enc, pb, pts_us, force_keyframe);
        CVPixelBufferRelease(pb);
        return ok;
    }
}

void lr_h264_encoder_set_bitrate(LRH264Encoder *enc, uint32_t bitrate_kbps) {
    if (!enc || bitrate_kbps == 0) return;
    pthread_mutex_lock(&enc->lock);
    enc->bitrate_kbps = bitrate_kbps;
    if (enc->session) {
        int32_t preset = __atomic_load_n(&g_macos_enc_preset, __ATOMIC_SEQ_CST);
        apply_vt_bitrate_limits(enc->session, bitrate_kbps, preset);
    }
    pthread_mutex_unlock(&enc->lock);
}

void lr_h264_encoder_set_fps(LRH264Encoder *enc, uint32_t fps) {
    if (!enc || fps == 0) return;
    pthread_mutex_lock(&enc->lock);
    enc->fps = fps;
    if (enc->session) {
        int32_t fps_val = (int32_t)fps;
        CFNumberRef fps_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &fps_val);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_ExpectedFrameRate, fps_num);
        CFRelease(fps_num);
        int32_t max_gop = (int32_t)(fps * 5);
        CFNumberRef gop_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &max_gop);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxKeyFrameInterval, gop_num);
        CFRelease(gop_num);
        double max_gop_dur = 5.0;
        CFNumberRef gop_dur_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberDoubleType, &max_gop_dur);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, gop_dur_num);
        CFRelease(gop_dur_num);
    }
    pthread_mutex_unlock(&enc->lock);
}

void lr_h264_encoder_request_keyframe(LRH264Encoder *enc) {
    if (!enc) return;
    pthread_mutex_lock(&enc->lock);
    enc->force_next_keyframe = true;
    pthread_mutex_unlock(&enc->lock);
}

bool lr_macos_priv_encoder_has_pending_keyframe(LRH264Encoder *enc) {
    if (!enc) return false;
    pthread_mutex_lock(&enc->lock);
    bool pending = enc->force_next_keyframe;
    pthread_mutex_unlock(&enc->lock);
    return pending;
}

bool lr_macos_priv_encoder_is_hevc(LRH264Encoder *enc) {
    if (!enc) return false;
    pthread_mutex_lock(&enc->lock);
    bool hevc = enc->is_hevc;
    pthread_mutex_unlock(&enc->lock);
    return hevc;
}

bool lr_h264_encoder_set_codec(LRH264Encoder *enc, bool is_hevc) {
    if (!enc) return false;
    pthread_mutex_lock(&enc->lock);
    if (enc->is_hevc == is_hevc && enc->session != NULL) {
        pthread_mutex_unlock(&enc->lock);
        return true;
    }
    if (enc->session) {
        // Drain and invalidate the previous session before changing codec metadata.
        VTCompressionSessionCompleteFrames(enc->session, kCMTimeInvalid);
        VTCompressionSessionInvalidate(enc->session);
        CFRelease(enc->session);
        enc->session = NULL;
    }
    enc->is_hevc = is_hevc;
    bool ok = configure_vt_session(enc);
    pthread_mutex_unlock(&enc->lock);
    return ok;
}

void lr_h264_encoder_destroy(LRH264Encoder *enc) {
    if (!enc) return;
    pthread_mutex_lock(&enc->lock);
    if (enc->session) {
        VTCompressionSessionCompleteFrames(enc->session, kCMTimeInvalid);
        VTCompressionSessionInvalidate(enc->session);
        CFRelease(enc->session);
        enc->session = NULL;
    }
    pthread_mutex_unlock(&enc->lock);
    pthread_mutex_destroy(&enc->lock);
    free(enc->annexb_buf);
    free(enc);
}

// ============================================================================
// VideoToolbox Hardware H.264 Decoder (Annex-B -> tight RGBA)
// ============================================================================

struct LRH264Decoder {
    VTDecompressionSessionRef session;
    CMVideoFormatDescriptionRef fmt;
    bool is_hevc;
    NSData *last_vps;
    NSData *last_sps;
    NSData *last_pps;
    NSData *pending_vps;
    NSData *pending_sps;
    NSData *pending_pps;
    uint8_t *rgba_buf;
    size_t rgba_cap;
    uint8_t *avcc_buf;
    size_t avcc_cap;
    LRDecodedFrameCb cb;
    LRDecodedSurfaceCb surface_cb;
    int32_t gpu_pref;
    void *ctx;
    pthread_mutex_t lock;
};

static inline void bgra_to_rgba_row(const uint8_t *src, uint8_t *dst, uint32_t width) {
    uint32_t x = 0;
#if defined(__aarch64__)
    static const uint8_t kShuffle[16] = {
        2, 1, 0, 3,
        6, 5, 4, 7,
        10, 9, 8, 11,
        14, 13, 12, 15,
    };
    static const uint8_t kAlpha[16] = {
        0, 0, 0, 255,
        0, 0, 0, 255,
        0, 0, 0, 255,
        0, 0, 0, 255,
    };
    const uint8x16_t tbl = vld1q_u8(kShuffle);
    const uint8x16_t alpha_mask = vld1q_u8(kAlpha);
    for (; x + 4 <= width; x += 4) {
        uint8x16_t px = vld1q_u8(src + (size_t)x * 4);
        uint8x16_t swz = vqtbl1q_u8(px, tbl);
        swz = vorrq_u8(swz, alpha_mask);
        vst1q_u8(dst + (size_t)x * 4, swz);
    }
#endif
    for (; x < width; x++) {
        dst[x * 4 + 0] = src[x * 4 + 2];
        dst[x * 4 + 1] = src[x * 4 + 1];
        dst[x * 4 + 2] = src[x * 4 + 0];
        dst[x * 4 + 3] = 255;
    }
}

static void vt_decode_output_cb(
    void *decompressionOutputRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTDecodeInfoFlags infoFlags,
    CVImageBufferRef imageBuffer,
    CMTime presentationTimeStamp,
    CMTime presentationDuration
) {
    (void)sourceFrameRefCon;
    (void)infoFlags;
    (void)presentationDuration;
    if (status != noErr || !imageBuffer) return;

    LRH264Decoder *dec = (LRH264Decoder *)decompressionOutputRefCon;
    if (!dec) return;

    // Zero-copy GPU path: retain the IOSurface-backed NV12 CVPixelBuffer and hand it straight up.
    if (dec->surface_cb) {
        uint32_t w = (uint32_t)CVPixelBufferGetWidth(imageBuffer);
        uint32_t h = (uint32_t)CVPixelBufferGetHeight(imageBuffer);
        if (w > 0 && h > 0) {
            uint64_t pts_us = cmtime_to_pts_us(presentationTimeStamp);
            CFRetain(imageBuffer);
            dec->surface_cb(dec->ctx, (void *)imageBuffer, w, h, pts_us);
        }
        return;
    }

    if (!dec->cb) return;

    CVPixelBufferLockBaseAddress(imageBuffer, kCVPixelBufferLock_ReadOnly);
    uint32_t w = (uint32_t)CVPixelBufferGetWidth(imageBuffer);
    uint32_t h = (uint32_t)CVPixelBufferGetHeight(imageBuffer);
    size_t bpr = CVPixelBufferGetBytesPerRow(imageBuffer);
    const uint8_t *src = (const uint8_t *)CVPixelBufferGetBaseAddress(imageBuffer);

    if (src && w > 0 && h > 0) {
        size_t out_len = (size_t)w * (size_t)h * 4;
        if (out_len > dec->rgba_cap) {
            uint8_t *nb = (uint8_t *)realloc(dec->rgba_buf, out_len);
            if (nb) {
                dec->rgba_buf = nb;
                dec->rgba_cap = out_len;
            }
        }
        if (dec->rgba_buf && dec->rgba_cap >= out_len) {
            for (uint32_t y = 0; y < h; y++) {
                const uint8_t *srow = src + y * bpr;
                uint8_t *drow = dec->rgba_buf + (size_t)y * w * 4;
                bgra_to_rgba_row(srow, drow, w);
            }
            uint64_t pts_us = (uint64_t)(CMTimeGetSeconds(presentationTimeStamp) * 1000000.0);
            dec->cb(dec->ctx, dec->rgba_buf, w, h, pts_us);
        }
    }
    CVPixelBufferUnlockBaseAddress(imageBuffer, kCVPixelBufferLock_ReadOnly);
}

static size_t find_start_code(const uint8_t *data, size_t len, size_t from, size_t *sc_len) {
    for (size_t i = from; i + 3 <= len; i++) {
        if (data[i] == 0 && data[i + 1] == 0) {
            if (data[i + 2] == 1) {
                if (sc_len) *sc_len = 3;
                return i;
            }
            if (i + 4 <= len && data[i + 2] == 0 && data[i + 3] == 1) {
                if (sc_len) *sc_len = 4;
                return i;
            }
        }
    }
    return len;
}

static bool create_vt_decompression_session(LRH264Decoder *dec) {
    NSDictionary *dest_attrs = dec->surface_cb
        ? @{
            (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey:
                @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
            (__bridge NSString *)kCVPixelBufferMetalCompatibilityKey: @YES,
        }
        : @{
            (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_32BGRA),
        };
    NSMutableDictionary *spec = [NSMutableDictionary dictionary];
    if (dec->gpu_pref == 3) {
        spec[(__bridge NSString *)kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder] = @NO;
    } else {
        spec[(__bridge NSString *)kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder] = @YES;
        bool has_gpu = false;
        uint64_t reg_id = select_metal_gpu_registry_id(dec->gpu_pref, &has_gpu);
        if (has_gpu) {
            if (@available(macOS 10.14, *)) {
                spec[(__bridge NSString *)kVTVideoDecoderSpecification_RequiredDecoderGPURegistryID] = @(reg_id);
            }
        }
    }
    VTDecompressionOutputCallbackRecord cb_rec = {
        .decompressionOutputCallback = vt_decode_output_cb,
        .decompressionOutputRefCon = dec,
    };
    OSStatus st = VTDecompressionSessionCreate(
        kCFAllocatorDefault,
        dec->fmt,
        (__bridge CFDictionaryRef)spec,
        (__bridge CFDictionaryRef)dest_attrs,
        &cb_rec,
        &dec->session
    );
    if (st != noErr || !dec->session) {
        st = VTDecompressionSessionCreate(
            kCFAllocatorDefault,
            dec->fmt,
            NULL,
            (__bridge CFDictionaryRef)dest_attrs,
            &cb_rec,
            &dec->session
        );
        if (st != noErr || !dec->session) {
            return false;
        }
    }
    VTSessionSetProperty(dec->session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
    return true;
}

static bool rebuild_decoder_session(LRH264Decoder *dec, NSData *sps, NSData *pps) {
    if (dec->session) {
        VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
        VTDecompressionSessionInvalidate(dec->session);
        CFRelease(dec->session);
        dec->session = NULL;
    }
    if (dec->fmt) {
        CFRelease(dec->fmt);
        dec->fmt = NULL;
    }
    dec->last_vps = nil;
    dec->last_sps = nil;
    dec->last_pps = nil;

    const uint8_t *param_ptrs[2] = {(const uint8_t *)sps.bytes, (const uint8_t *)pps.bytes};
    size_t param_sizes[2] = {sps.length, pps.length};
    OSStatus st = CMVideoFormatDescriptionCreateFromH264ParameterSets(
        kCFAllocatorDefault,
        2,
        param_ptrs,
        param_sizes,
        4,
        &dec->fmt
    );
    if (st != noErr || !dec->fmt) return false;
    if (!create_vt_decompression_session(dec)) return false;
    dec->last_vps = nil;
    dec->last_sps = [sps copy];
    dec->last_pps = [pps copy];
    return true;
}

static bool rebuild_hevc_decoder_session(LRH264Decoder *dec, NSData *vps, NSData *sps, NSData *pps) {
    if (dec->session) {
        VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
        VTDecompressionSessionInvalidate(dec->session);
        CFRelease(dec->session);
        dec->session = NULL;
    }
    if (dec->fmt) {
        CFRelease(dec->fmt);
        dec->fmt = NULL;
    }
    dec->last_vps = nil;
    dec->last_sps = nil;
    dec->last_pps = nil;

    const uint8_t *param_ptrs[3] = {
        (const uint8_t *)vps.bytes,
        (const uint8_t *)sps.bytes,
        (const uint8_t *)pps.bytes,
    };
    size_t param_sizes[3] = {vps.length, sps.length, pps.length};
    OSStatus st = CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        kCFAllocatorDefault,
        3,
        param_ptrs,
        param_sizes,
        4,
        NULL,
        &dec->fmt
    );
    if (st != noErr || !dec->fmt) return false;
    if (!create_vt_decompression_session(dec)) return false;
    dec->last_vps = [vps copy];
    dec->last_sps = [sps copy];
    dec->last_pps = [pps copy];
    return true;
}

LRH264Decoder *lr_h264_decoder_create(bool is_hevc, LRDecodedFrameCb cb, void *ctx) {
    LRH264Decoder *dec = (LRH264Decoder *)calloc(1, sizeof(LRH264Decoder));
    if (!dec) return NULL;
    dec->is_hevc = is_hevc;
    dec->cb = cb;
    dec->ctx = ctx;
    pthread_mutex_init(&dec->lock, NULL);
    return dec;
}

LRH264Decoder *lr_h264_decoder_create_nv12(
    int32_t gpu_pref,
    bool is_hevc,
    LRDecodedSurfaceCb cb,
    void *ctx
) {
    LRH264Decoder *dec = (LRH264Decoder *)calloc(1, sizeof(LRH264Decoder));
    if (!dec) return NULL;
    dec->is_hevc = is_hevc;
    dec->surface_cb = cb;
    dec->gpu_pref = gpu_pref;
    dec->ctx = ctx;
    pthread_mutex_init(&dec->lock, NULL);
    return dec;
}

void *lr_cvpixelbuffer_retain(void *pb) {
    if (!pb) return NULL;
    return (void *)CFRetain((CFTypeRef)pb);
}

void lr_cvpixelbuffer_release(void *pb) {
    if (!pb) return;
    CFRelease((CFTypeRef)pb);
}

static inline uint8_t clamp_u8_int(int v) {
    return v < 0 ? 0 : (v > 255 ? 255 : (uint8_t)v);
}

bool lr_cvpixelbuffer_nv12_to_rgba(void *pb_ptr, uint8_t *out_rgba, size_t out_len) {
    if (!pb_ptr || !out_rgba) return false;
    CVPixelBufferRef pb = (CVPixelBufferRef)pb_ptr;
    uint32_t w = (uint32_t)CVPixelBufferGetWidth(pb);
    uint32_t h = (uint32_t)CVPixelBufferGetHeight(pb);
    if (w == 0 || h == 0 || CVPixelBufferGetPlaneCount(pb) < 2) return false;
    size_t row_bytes = (size_t)w * 4;
    if (h > SIZE_MAX / row_bytes || out_len < (size_t)h * row_bytes) return false;

    if (CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return false;
    }
    const uint8_t *y_plane = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 0);
    const uint8_t *uv_plane = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 1);
    size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
    size_t uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1);
    size_t y_h = CVPixelBufferGetHeightOfPlane(pb, 0);
    size_t uv_h = CVPixelBufferGetHeightOfPlane(pb, 1);
    size_t need_uv_row = ((size_t)(w + 1) / 2) * 2;
    size_t need_uv_h = (size_t)(h + 1) / 2;
    bool ok = (y_plane != NULL && uv_plane != NULL
        && y_h >= h && uv_h >= need_uv_h
        && y_stride >= w && uv_stride >= need_uv_row);
    if (ok) {
        // BT.709 video-range YCbCr -> RGBA (fixed-point integer math)
        for (uint32_t y = 0; y < h; y++) {
            const uint8_t *yr = y_plane + y * y_stride;
            const uint8_t *uvr = uv_plane + (y / 2) * uv_stride;
            uint8_t *dst = out_rgba + (size_t)y * row_bytes;
            for (uint32_t x = 0; x < w; x++) {
                int c = (int)yr[x] - 16;
                int d = (int)uvr[(x & ~1u)] - 128;
                int e = (int)uvr[(x & ~1u) + 1] - 128;
                int r = (298 * c + 459 * e + 128) >> 8;
                int g = (298 * c - 55 * d - 136 * e + 128) >> 8;
                int b = (298 * c + 541 * d + 128) >> 8;
                dst[x * 4 + 0] = clamp_u8_int(r);
                dst[x * 4 + 1] = clamp_u8_int(g);
                dst[x * 4 + 2] = clamp_u8_int(b);
                dst[x * 4 + 3] = 255;
            }
        }
    }
    CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
    return ok;
}

bool lr_metal_create_nv12_textures(
    void *mtl_device_ptr,
    void *cv_pixel_buffer_ptr,
    void **out_y_tex,
    void **out_uv_tex
) {
    if (!mtl_device_ptr || !cv_pixel_buffer_ptr || !out_y_tex || !out_uv_tex) return false;
    *out_y_tex = NULL;
    *out_uv_tex = NULL;

    @autoreleasepool {
        id<MTLDevice> dev = (__bridge id<MTLDevice>)mtl_device_ptr;
        CVPixelBufferRef pb = (CVPixelBufferRef)cv_pixel_buffer_ptr;
        IOSurfaceRef surface = CVPixelBufferGetIOSurface(pb);
        if (!surface) return false;

        size_t y_w = CVPixelBufferGetWidthOfPlane(pb, 0);
        size_t y_h = CVPixelBufferGetHeightOfPlane(pb, 0);
        size_t uv_w = CVPixelBufferGetWidthOfPlane(pb, 1);
        size_t uv_h = CVPixelBufferGetHeightOfPlane(pb, 1);
        if (y_w == 0 || y_h == 0 || uv_w == 0 || uv_h == 0) return false;

        MTLStorageMode mode = [dev hasUnifiedMemory] ? MTLStorageModeShared : MTLStorageModeManaged;

        MTLTextureDescriptor *y_desc = [MTLTextureDescriptor
            texture2DDescriptorWithPixelFormat:MTLPixelFormatR8Unorm
                                         width:y_w
                                        height:y_h
                                     mipmapped:NO];
        y_desc.usage = MTLTextureUsageShaderRead;
        y_desc.storageMode = mode;

        MTLTextureDescriptor *uv_desc = [MTLTextureDescriptor
            texture2DDescriptorWithPixelFormat:MTLPixelFormatRG8Unorm
                                         width:uv_w
                                        height:uv_h
                                     mipmapped:NO];
        uv_desc.usage = MTLTextureUsageShaderRead;
        uv_desc.storageMode = mode;

        id<MTLTexture> y_tex = [dev newTextureWithDescriptor:y_desc iosurface:surface plane:0];
        id<MTLTexture> uv_tex = [dev newTextureWithDescriptor:uv_desc iosurface:surface plane:1];
        if (!y_tex || !uv_tex) {
            return false;
        }

        *out_y_tex = (__bridge_retained void *)y_tex;
        *out_uv_tex = (__bridge_retained void *)uv_tex;
        return true;
    }
}

void *lr_metal_default_device(void) {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    return dev ? (__bridge_retained void *)dev : NULL;
}

void lr_metal_release_obj(void *obj) {
    if (!obj) return;
    id o = (__bridge_transfer id)obj;
    (void)o;
}

bool lr_h264_decoder_decode_annexb(
    LRH264Decoder *dec,
    const uint8_t *data,
    size_t len,
    uint64_t pts_us
) {
    if (!dec || !data || len < 4) return false;
    @autoreleasepool {
        pthread_mutex_lock(&dec->lock);

        NSData *new_vps = nil;
        NSData *new_sps = nil;
        NSData *new_pps = nil;

        // Reuse AVCC scratch buffer to avoid per-frame ObjC NSMutableData allocations.
        size_t need_cap = len + 64;
        if (need_cap > dec->avcc_cap) {
            uint8_t *nb = (uint8_t *)realloc(dec->avcc_buf, need_cap);
            if (!nb) {
                pthread_mutex_unlock(&dec->lock);
                return false;
            }
            dec->avcc_buf = nb;
            dec->avcc_cap = need_cap;
        }
        size_t avcc_len = 0;

        size_t sc_len = 0;
        size_t pos = find_start_code(data, len, 0, &sc_len);
        while (pos < len) {
            size_t nalu_start = pos + sc_len;
            size_t next_sc_len = 0;
            size_t next_pos = find_start_code(data, len, nalu_start, &next_sc_len);
            size_t nalu_len = next_pos - nalu_start;

            if (nalu_len > 0) {
                if (dec->is_hevc) {
                    uint8_t nalu_type = (data[nalu_start] >> 1) & 0x3F;
                    if (nalu_type == 32) {
                        new_vps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                        dec->pending_vps = new_vps;
                    } else if (nalu_type == 33) {
                        new_sps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                        dec->pending_sps = new_sps;
                    } else if (nalu_type == 34) {
                        new_pps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                        dec->pending_pps = new_pps;
                    } else if (nalu_type != 35 && nalu_type != 39 && nalu_type != 40) {
                        size_t grow_need = avcc_len + 4 + nalu_len;
                        if (grow_need > dec->avcc_cap) {
                            size_t ncap = grow_need + 4096;
                            uint8_t *nb = (uint8_t *)realloc(dec->avcc_buf, ncap);
                            if (!nb) {
                                pthread_mutex_unlock(&dec->lock);
                                return false;
                            }
                            dec->avcc_buf = nb;
                            dec->avcc_cap = ncap;
                        }
                        uint32_t be_len = CFSwapInt32HostToBig((uint32_t)nalu_len);
                        memcpy(dec->avcc_buf + avcc_len, &be_len, 4);
                        memcpy(dec->avcc_buf + avcc_len + 4, data + nalu_start, nalu_len);
                        avcc_len += 4 + nalu_len;
                    }
                } else {
                    uint8_t nalu_type = data[nalu_start] & 0x1F;
                    if (nalu_type == 7) {
                        new_sps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                        dec->pending_sps = new_sps;
                    } else if (nalu_type == 8) {
                        new_pps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                        dec->pending_pps = new_pps;
                    } else if (nalu_type != 9 && nalu_type != 6) {
                        size_t grow_need = avcc_len + 4 + nalu_len;
                        if (grow_need > dec->avcc_cap) {
                            size_t ncap = grow_need + 4096;
                            uint8_t *nb = (uint8_t *)realloc(dec->avcc_buf, ncap);
                            if (!nb) {
                                pthread_mutex_unlock(&dec->lock);
                                return false;
                            }
                            dec->avcc_buf = nb;
                            dec->avcc_cap = ncap;
                        }
                        uint32_t be_len = CFSwapInt32HostToBig((uint32_t)nalu_len);
                        memcpy(dec->avcc_buf + avcc_len, &be_len, 4);
                        memcpy(dec->avcc_buf + avcc_len + 4, data + nalu_start, nalu_len);
                        avcc_len += 4 + nalu_len;
                    }
                }
            }
            pos = next_pos;
            sc_len = next_sc_len;
        }

        if (dec->is_hevc) {
            NSData *vps = dec->pending_vps;
            NSData *sps = dec->pending_sps;
            NSData *pps = dec->pending_pps;
            if ((new_vps || new_sps || new_pps) && vps && sps && pps) {
                bool changed = !dec->session || !dec->fmt
                    || !dec->last_vps || !dec->last_sps || !dec->last_pps
                    || ![dec->last_vps isEqualToData:vps]
                    || ![dec->last_sps isEqualToData:sps]
                    || ![dec->last_pps isEqualToData:pps];
                if (changed) {
                    if (!rebuild_hevc_decoder_session(dec, vps, sps, pps)) {
                        pthread_mutex_unlock(&dec->lock);
                        return false;
                    }
                }
            }
        } else {
            NSData *sps = dec->pending_sps;
            NSData *pps = dec->pending_pps;
            if ((new_sps || new_pps) && sps && pps) {
                bool changed = !dec->session || !dec->fmt
                    || !dec->last_sps || !dec->last_pps
                    || ![dec->last_sps isEqualToData:sps]
                    || ![dec->last_pps isEqualToData:pps];
                if (changed) {
                    if (!rebuild_decoder_session(dec, sps, pps)) {
                        pthread_mutex_unlock(&dec->lock);
                        return false;
                    }
                }
            }
        }

        if (!dec->session || !dec->fmt || avcc_len == 0) {
            pthread_mutex_unlock(&dec->lock);
            return (new_vps != nil || new_sps != nil || new_pps != nil);
        }

        // Zero-copy wrap: VTDecompressionSessionDecodeFrame runs synchronously (flags=0) under dec->lock.
        CMBlockBufferRef block = NULL;
        OSStatus st = CMBlockBufferCreateWithMemoryBlock(
            kCFAllocatorDefault,
            dec->avcc_buf,
            avcc_len,
            kCFAllocatorNull,
            NULL,
            0,
            avcc_len,
            0,
            &block
        );
        if (st != noErr || !block) {
            pthread_mutex_unlock(&dec->lock);
            return false;
        }

        CMSampleBufferRef sample = NULL;
        const size_t sample_size = avcc_len;
        CMSampleTimingInfo timing = {
            .duration = kCMTimeInvalid,
            .presentationTimeStamp = CMTimeMake((int64_t)pts_us, 1000000),
            .decodeTimeStamp = kCMTimeInvalid,
        };
        st = CMSampleBufferCreateReady(
            kCFAllocatorDefault,
            block,
            dec->fmt,
            1,
            1,
            &timing,
            1,
            &sample_size,
            &sample
        );
        CFRelease(block);
        if (st != noErr || !sample) {
            pthread_mutex_unlock(&dec->lock);
            return false;
        }

        VTDecodeInfoFlags out_flags = 0;
        st = VTDecompressionSessionDecodeFrame(
            dec->session,
            sample,
            0, // synchronous low-latency decode (callback runs inline before return)
            NULL,
            &out_flags
        );
        CFRelease(sample);
        pthread_mutex_unlock(&dec->lock);
        return (st == noErr);
    }
}

void lr_h264_decoder_destroy(LRH264Decoder *dec) {
    if (!dec) return;
    pthread_mutex_lock(&dec->lock);
    if (dec->session) {
        VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
        VTDecompressionSessionInvalidate(dec->session);
        CFRelease(dec->session);
        dec->session = NULL;
    }
    if (dec->fmt) {
        CFRelease(dec->fmt);
        dec->fmt = NULL;
    }
    if (dec->rgba_buf) {
        free(dec->rgba_buf);
        dec->rgba_buf = NULL;
        dec->rgba_cap = 0;
    }
    if (dec->avcc_buf) {
        free(dec->avcc_buf);
        dec->avcc_buf = NULL;
        dec->avcc_cap = 0;
    }
    dec->pending_vps = nil;
    dec->pending_sps = nil;
    dec->pending_pps = nil;
    dec->last_vps = nil;
    dec->last_sps = nil;
    dec->last_pps = nil;
    pthread_mutex_unlock(&dec->lock);
    pthread_mutex_destroy(&dec->lock);
    free(dec);
}
