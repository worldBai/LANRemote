#import "macos_internal.h"

// ============================================================================
// ScreenCaptureKit + VideoToolbox Zero-Copy Capture Pipeline
// ============================================================================

@interface LRCaptureDelegate : NSObject <SCStreamOutput, SCStreamDelegate>
@property (nonatomic, assign) LRH264Encoder *encoder;
@property (nonatomic, assign) uint64_t startUptimeNs;
@property (atomic, assign) BOOL stopped;
@property (nonatomic, assign) CVPixelBufferRef lastPb;
@property (nonatomic, assign) uint64_t lastFrameNs;
- (void)clearLastPixelBuffer;
@end

@implementation LRCaptureDelegate
- (void)clearLastPixelBuffer {
    if (_lastPb) {
        CVPixelBufferRelease(_lastPb);
        _lastPb = NULL;
    }
    _lastFrameNs = 0;
}

- (void)dealloc {
    if (_lastPb) {
        CVPixelBufferRelease(_lastPb);
        _lastPb = NULL;
    }
}

- (void)stream:(SCStream *)stream
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
        ofType:(SCStreamOutputType)type {
    (void)stream;
    if (type != SCStreamOutputTypeScreen || !self.encoder) return;
    if (!CMSampleBufferDataIsReady(sampleBuffer)) return;

    CVPixelBufferRef pb = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pb) return;

    uint64_t now_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    uint64_t pts_us = (now_ns >= self.startUptimeNs) ? (now_ns - self.startUptimeNs) / 1000 : 0;
    if (_lastPb != pb) {
        CVPixelBufferRef retained = CVPixelBufferRetain(pb);
        if (_lastPb) CVPixelBufferRelease(_lastPb);
        _lastPb = retained;
    }
    _lastFrameNs = now_ns;
    lr_macos_priv_encode_pixel_buffer(self.encoder, pb, pts_us, false);
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    (void)stream;
    self.stopped = YES;
    fprintf(
        stderr,
        "[lr-mac-cap] SCStream didStopWithError: %s\n",
        error ? error.localizedDescription.UTF8String : "none"
    );
    fflush(stderr);
}
@end

struct LRCaptureSession {
    SCStream *stream;
    LRCaptureDelegate *delegate;
    LRH264Encoder *encoder;
    dispatch_queue_t sample_queue;
    dispatch_source_t idle_timer;
    uint32_t display_id;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t *excluded_window_ids;
    int32_t excluded_count;
    bool show_cursor;
    bool is_hevc;
};

static bool excluded_ids_equal(
    const uint32_t *a,
    int32_t a_count,
    const uint32_t *b,
    int32_t b_count
) {
    int32_t na = (a && a_count > 0) ? a_count : 0;
    int32_t nb = (b && b_count > 0) ? b_count : 0;
    if (na != nb) return false;
    if (na == 0) return true;
    return memcmp(a, b, (size_t)na * sizeof(uint32_t)) == 0;
}

static void save_excluded_ids(LRCaptureSession *sess, const uint32_t *ids, int32_t count) {
    free(sess->excluded_window_ids);
    sess->excluded_window_ids = NULL;
    sess->excluded_count = 0;
    if (ids && count > 0) {
        size_t bytes = (size_t)count * sizeof(uint32_t);
        uint32_t *copy = (uint32_t *)malloc(bytes);
        if (copy) {
            memcpy(copy, ids, bytes);
            sess->excluded_window_ids = copy;
            sess->excluded_count = count;
        }
    }
}

SCShareableContent *lr_macos_priv_fetch_shareable_content_sync(NSError **out_err) {
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    __block SCShareableContent *result = nil;
    __block NSError *err = nil;
    [SCShareableContent getShareableContentWithCompletionHandler:^(SCShareableContent *content, NSError *error) {
        result = content;
        err = error;
        dispatch_semaphore_signal(sem);
    }];
    dispatch_time_t timeout = dispatch_time(DISPATCH_TIME_NOW, (int64_t)(5 * NSEC_PER_SEC));
    if (dispatch_semaphore_wait(sem, timeout) != 0) {
        if (out_err) {
            *out_err = [NSError errorWithDomain:@"LANRemote" code:-1 userInfo:@{
                NSLocalizedDescriptionKey: @"Timed out waiting for SCShareableContent"
            }];
        }
        return nil;
    }
    if (out_err) *out_err = err;
    return result;
}

// WindowServer can lag slightly behind orderFrontRegardless before exposing new window IDs
// in SCShareableContent; retry briefly until every requested excluded window is present.
static SCShareableContent *fetch_shareable_content_with_excluded(
    const uint32_t *excluded_ids,
    int32_t excluded_count,
    NSError **out_err
) {
    SCShareableContent *content = lr_macos_priv_fetch_shareable_content_sync(out_err);
    if (!content || !excluded_ids || excluded_count <= 0) {
        return content;
    }
    for (int attempt = 0; attempt < 8; attempt++) {
        int32_t matched = 0;
        for (int32_t i = 0; i < excluded_count; i++) {
            for (SCWindow *w in content.windows) {
                if (w.windowID == excluded_ids[i]) {
                    matched++;
                    break;
                }
            }
        }
        if (matched >= excluded_count) {
            break;
        }
        usleep(25000);
        NSError *retry_err = nil;
        SCShareableContent *next = lr_macos_priv_fetch_shareable_content_sync(&retry_err);
        if (next) {
            content = next;
        } else if (out_err && !*out_err) {
            *out_err = retry_err;
        }
    }
    return content;
}

static SCContentFilter *build_filter(
    SCShareableContent *content,
    uint32_t display_id,
    const uint32_t *excluded_ids,
    int32_t excluded_count,
    CGDirectDisplayID *out_selected_did
) {
    SCDisplay *target = nil;
    for (SCDisplay *d in content.displays) {
        if (d.displayID == display_id) {
            target = d;
            break;
        }
    }
    if (!target) target = content.displays.firstObject;
    if (!target) return nil;
    if (out_selected_did) {
        *out_selected_did = target.displayID;
    }

    NSMutableArray<SCWindow *> *excluded = [NSMutableArray array];
    if (excluded_ids && excluded_count > 0) {
        for (SCWindow *w in content.windows) {
            for (int32_t i = 0; i < excluded_count; i++) {
                if (w.windowID == excluded_ids[i]) {
                    [excluded addObject:w];
                    break;
                }
            }
        }
    }
    return [[SCContentFilter alloc] initWithDisplay:target excludingWindows:excluded];
}

static SCStreamConfiguration *build_stream_config(uint32_t width, uint32_t height, uint32_t fps, bool show_cursor) {
    SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
    cfg.width = (size_t)(width & ~1u);
    cfg.height = (size_t)(height & ~1u);
    cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
    cfg.colorMatrix = kCGDisplayStreamYCbCrMatrix_ITU_R_709_2;
    cfg.colorSpaceName = kCGColorSpaceSRGB;
    cfg.minimumFrameInterval = CMTimeMake(1, (int32_t)(fps > 0 ? fps : 60));
    cfg.queueDepth = 5;
    cfg.scalesToFit = YES;
    cfg.showsCursor = show_cursor ? YES : NO;
    return cfg;
}

LRCaptureSession *lr_capture_start(
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    const uint32_t *excluded_window_ids,
    int32_t excluded_count,
    int32_t gpu_pref,
    bool is_hevc,
    LREncodedPacketCb cb,
    void *ctx,
    char *err_buf,
    int32_t err_buf_len
) {
    if (@available(macOS 12.3, *)) {
        @autoreleasepool {
            NSError *sc_err = nil;
            SCShareableContent *content = fetch_shareable_content_with_excluded(excluded_window_ids, excluded_count, &sc_err);
            if (!content) {
                lr_macos_priv_write_err(err_buf, err_buf_len, sc_err ? sc_err.localizedDescription.UTF8String : "no shareable content");
                return NULL;
            }
            uint32_t eff_did = lr_macos_priv_effective_display_id(display_id);
            CGDirectDisplayID selected_did = 0;
            SCContentFilter *filter = build_filter(content, eff_did, excluded_window_ids, excluded_count, &selected_did);
            if (!filter) {
                lr_macos_priv_write_err(err_buf, err_buf_len, "no display found for capture");
                return NULL;
            }

            uint32_t safe_w = width & ~1u;
            uint32_t safe_h = height & ~1u;
            if (safe_w < 320) safe_w = 320;
            if (safe_h < 240) safe_h = 240;

            LRH264Encoder *enc = lr_h264_encoder_create(safe_w, safe_h, fps, bitrate_kbps, gpu_pref, is_hevc, cb, ctx);
            if (!enc) {
                lr_macos_priv_write_err(err_buf, err_buf_len, "failed to create VideoToolbox encoder");
                return NULL;
            }

            LRCaptureDelegate *delegate = [[LRCaptureDelegate alloc] init];
            delegate.encoder = enc;
            delegate.startUptimeNs = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);

            SCStreamConfiguration *cfg = build_stream_config(safe_w, safe_h, fps, false);
            SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:delegate];
            dispatch_queue_attr_t q_attr = dispatch_queue_attr_make_with_qos_class(
                DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INTERACTIVE, 0
            );
            dispatch_queue_t q = dispatch_queue_create("com.lanremote.capture", q_attr);

            NSError *add_err = nil;
            if (![stream addStreamOutput:delegate type:SCStreamOutputTypeScreen sampleHandlerQueue:q error:&add_err]) {
                lr_macos_priv_write_err(err_buf, err_buf_len, add_err ? add_err.localizedDescription.UTF8String : "addStreamOutput failed");
                lr_h264_encoder_destroy(enc);
                return NULL;
            }

            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            __block NSError *start_err = nil;
            [stream startCaptureWithCompletionHandler:^(NSError *error) {
                start_err = error;
                dispatch_semaphore_signal(sem);
            }];
            long wait_res = dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(5 * NSEC_PER_SEC)));
            if (wait_res != 0) {
                lr_macos_priv_write_err(err_buf, err_buf_len, "SCStream startCapture timed out");
                [stream stopCaptureWithCompletionHandler:^(NSError *e) { (void)e; }];
                [stream removeStreamOutput:delegate type:SCStreamOutputTypeScreen error:nil];
                dispatch_sync(q, ^{
                    delegate.encoder = NULL;
                });
                lr_h264_encoder_destroy(enc);
                return NULL;
            }
            if (start_err) {
                lr_macos_priv_write_err(err_buf, err_buf_len, start_err.localizedDescription.UTF8String);
                [stream removeStreamOutput:delegate type:SCStreamOutputTypeScreen error:nil];
                dispatch_sync(q, ^{
                    delegate.encoder = NULL;
                });
                lr_h264_encoder_destroy(enc);
                return NULL;
            }

            LRCaptureSession *sess = (LRCaptureSession *)calloc(1, sizeof(LRCaptureSession));
            if (!sess) {
                dispatch_sync(q, ^{
                    delegate.encoder = NULL;
                });
                [stream stopCaptureWithCompletionHandler:^(NSError *e) { (void)e; }];
                lr_h264_encoder_destroy(enc);
                lr_macos_priv_write_err(err_buf, err_buf_len, "Out of memory");
                return NULL;
            }
            sess->stream = stream;
            sess->delegate = delegate;
            sess->encoder = enc;
            sess->sample_queue = q;
            sess->display_id = selected_did ? selected_did : eff_did;
            sess->width = safe_w;
            sess->height = safe_h;
            sess->fps = fps;
            save_excluded_ids(sess, excluded_window_ids, excluded_count);
            sess->is_hevc = lr_capture_is_hevc(sess);

            // ScreenCaptureKit suppresses callbacks on static desktops; re-encode the retained frame
            // to fulfill keyframe requests promptly and keep the decoder warm (~4 Hz idle heartbeat).
            dispatch_source_t idle_timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, q);
            if (idle_timer) {
                LRCaptureDelegate *weak_del = delegate;
                dispatch_source_set_timer(
                    idle_timer,
                    dispatch_time(DISPATCH_TIME_NOW, (int64_t)(150 * NSEC_PER_MSEC)),
                    (uint64_t)(150 * NSEC_PER_MSEC),
                    (uint64_t)(20 * NSEC_PER_MSEC)
                );
                dispatch_source_set_event_handler(idle_timer, ^{
                    LRH264Encoder *t_enc = weak_del.encoder;
                    CVPixelBufferRef t_pb = weak_del.lastPb;
                    if (!t_enc || !t_pb || weak_del.stopped) return;
                    uint64_t now_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
                    uint64_t last_ns = weak_del.lastFrameNs;
                    if (last_ns == 0 || now_ns < last_ns) return;
                    uint64_t idle_ns = now_ns - last_ns;
                    bool kf_due = lr_macos_priv_encoder_has_pending_keyframe(t_enc) && idle_ns >= 50000000ULL;
                    bool heartbeat_due = idle_ns >= 250000000ULL;
                    if (kf_due || heartbeat_due) {
                        uint64_t pts_us = (now_ns >= weak_del.startUptimeNs)
                            ? (now_ns - weak_del.startUptimeNs) / 1000
                            : 0;
                        weak_del.lastFrameNs = now_ns;
                        lr_macos_priv_encode_pixel_buffer(t_enc, t_pb, pts_us, kf_due);
                    }
                });
                dispatch_resume(idle_timer);
                sess->idle_timer = idle_timer;
            }
            return sess;
        }
    }
    lr_macos_priv_write_err(err_buf, err_buf_len, "ScreenCaptureKit requires macOS 12.3+");
    return NULL;
}

bool lr_capture_reconfigure(
    LRCaptureSession *sess,
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    const uint32_t *excluded_window_ids,
    int32_t excluded_count
) {
    if (!sess || !sess->delegate || !sess->encoder) return false;
    @autoreleasepool {
        uint32_t safe_w = width & ~1u;
        uint32_t safe_h = height & ~1u;
        if (safe_w < 320) safe_w = 320;
        if (safe_h < 240) safe_h = 240;

        uint32_t eff_did = lr_macos_priv_effective_display_id(display_id);
        uint32_t next_fps = (fps > 0) ? fps : sess->fps;
        bool fps_changed = (next_fps != sess->fps);
        bool size_changed = (safe_w != sess->width || safe_h != sess->height);
        bool display_changed = (eff_did != sess->display_id);
        bool stream_stopped = sess->delegate.stopped || !sess->stream;
        bool excluded_changed = !excluded_ids_equal(
            sess->excluded_window_ids,
            sess->excluded_count,
            excluded_window_ids,
            excluded_count
        );

        if (fps_changed) {
            lr_h264_encoder_set_fps(sess->encoder, next_fps);
        }
        if (bitrate_kbps > 0) {
            lr_h264_encoder_set_bitrate(sess->encoder, bitrate_kbps);
        }

        __block bool ok = true;
        bool filter_updated = false;
        bool need_restart = display_changed || stream_stopped;

        if (need_restart) {
            NSError *sc_err = nil;
            SCShareableContent *content = nil;
            bool found_disp = false;
            for (int attempt = 0; attempt < 15; attempt++) {
                content = fetch_shareable_content_with_excluded(excluded_window_ids, excluded_count, &sc_err);
                if (content) {
                    for (SCDisplay *d in content.displays) {
                        if (d.displayID == eff_did) {
                            found_disp = true;
                            fprintf(
                                stderr,
                                "[lr-mac-cap] found SCDisplay id=%u size=%ldx%ld (attempt=%d)\n",
                                d.displayID, (long)d.width, (long)d.height, attempt
                            );
                            fflush(stderr);
                            break;
                        }
                    }
                    if (found_disp) break;
                }
                usleep(80000);
            }
            if (!content) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] restart failed: no shareable content err=%s\n",
                    sc_err ? sc_err.localizedDescription.UTF8String : "none"
                );
                fflush(stderr);
                return false;
            }
            if (!found_disp) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] WARNING: eff_did=%u not in SCShareableContent (count=%lu):\n",
                    eff_did, (unsigned long)content.displays.count
                );
                for (SCDisplay *d in content.displays) {
                    fprintf(stderr, "  SCDisplay id=%u size=%ldx%ld\n", d.displayID, (long)d.width, (long)d.height);
                }
                fflush(stderr);
            }

            CGDirectDisplayID selected_did = 0;
            SCContentFilter *filter = build_filter(content, eff_did, excluded_window_ids, excluded_count, &selected_did);
            if (!filter) {
                fprintf(stderr, "[lr-mac-cap] restart failed: build_filter returned nil for did=%u\n", eff_did);
                fflush(stderr);
                return false;
            }
            SCStreamConfiguration *cfg = build_stream_config(safe_w, safe_h, next_fps, sess->show_cursor);

            // Stop and remove output on the old stream BEFORE draining sample_queue so no
            // late callback from old_stream can race on encoder or poison the new delegate.
            SCStream *old_stream = sess->stream;
            LRCaptureDelegate *old_delegate = sess->delegate;
            uint64_t start_uptime_ns = old_delegate.startUptimeNs;
            sess->stream = nil;
            if (old_stream) {
                dispatch_semaphore_t stop_sem = dispatch_semaphore_create(0);
                [old_stream stopCaptureWithCompletionHandler:^(NSError *stop_err) {
                    (void)stop_err;
                    dispatch_semaphore_signal(stop_sem);
                }];
                dispatch_semaphore_wait(stop_sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(2 * NSEC_PER_SEC)));
                [old_stream removeStreamOutput:old_delegate type:SCStreamOutputTypeScreen error:nil];
            }
            dispatch_sync(sess->sample_queue, ^{
                old_delegate.encoder = NULL;
            });

            LRCaptureDelegate *new_delegate = [[LRCaptureDelegate alloc] init];
            new_delegate.startUptimeNs = start_uptime_ns;
            new_delegate.encoder = sess->encoder;

            SCStream *new_stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:new_delegate];
            NSError *add_err = nil;
            if (![new_stream addStreamOutput:new_delegate type:SCStreamOutputTypeScreen sampleHandlerQueue:sess->sample_queue error:&add_err]) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] restart addStreamOutput failed: %s\n",
                    add_err ? add_err.localizedDescription.UTF8String : "unknown"
                );
                fflush(stderr);
                dispatch_sync(sess->sample_queue, ^{
                    new_delegate.encoder = NULL;
                });
                return false;
            }
            dispatch_semaphore_t start_sem = dispatch_semaphore_create(0);
            __block NSError *start_err = nil;
            [new_stream startCaptureWithCompletionHandler:^(NSError *error) {
                start_err = error;
                dispatch_semaphore_signal(start_sem);
            }];
            long start_wait = dispatch_semaphore_wait(start_sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(5 * NSEC_PER_SEC)));
            if (start_wait != 0) {
                // Never read __block NSError * after timeout; completion handler may still write it.
                fprintf(stderr, "[lr-mac-cap] restart startCapture failed: timeout\n");
                fflush(stderr);
                [new_stream stopCaptureWithCompletionHandler:^(NSError *e) { (void)e; }];
                [new_stream removeStreamOutput:new_delegate type:SCStreamOutputTypeScreen error:nil];
                dispatch_sync(sess->sample_queue, ^{
                    new_delegate.encoder = NULL;
                });
                return false;
            }
            if (start_err) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] restart startCapture failed: %s\n",
                    start_err.localizedDescription.UTF8String
                );
                fflush(stderr);
                [new_stream removeStreamOutput:new_delegate type:SCStreamOutputTypeScreen error:nil];
                dispatch_sync(sess->sample_queue, ^{
                    new_delegate.encoder = NULL;
                });
                return false;
            }

            uint32_t actual_did = selected_did ? selected_did : eff_did;
            sess->stream = new_stream;
            sess->delegate = new_delegate;
            sess->display_id = actual_did;
            sess->width = safe_w;
            sess->height = safe_h;
            sess->fps = next_fps;
            save_excluded_ids(sess, excluded_window_ids, excluded_count);
            lr_h264_encoder_request_keyframe(sess->encoder);
            fprintf(
                stderr,
                "[lr-mac-cap] restarted SCStream ok did=%u target=%ux%u\n",
                actual_did, safe_w, safe_h
            );
            fflush(stderr);
            return true;
        }

        if (excluded_changed) {
            NSError *sc_err = nil;
            SCShareableContent *content = fetch_shareable_content_with_excluded(excluded_window_ids, excluded_count, &sc_err);
            if (!content) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] updateContentFilter fetch failed: %s\n",
                    sc_err ? sc_err.localizedDescription.UTF8String : "none"
                );
                fflush(stderr);
                ok = false;
            } else {
                SCContentFilter *filter = build_filter(content, eff_did, excluded_window_ids, excluded_count, NULL);
                if (!filter) {
                    ok = false;
                } else {
                    dispatch_semaphore_t fsem = dispatch_semaphore_create(0);
                    __block bool filter_ok = true;
                    __block NSError *flt_err = nil;
                    [sess->stream updateContentFilter:filter completionHandler:^(NSError *error) {
                        if (error) {
                            filter_ok = false;
                            flt_err = error;
                        }
                        dispatch_semaphore_signal(fsem);
                    }];
                    long flt_wait = dispatch_semaphore_wait(fsem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));
                    if (flt_wait != 0) {
                        fprintf(stderr, "[lr-mac-cap] updateContentFilter failed: timeout\n");
                        fflush(stderr);
                        ok = false;
                    } else if (!filter_ok) {
                        fprintf(
                            stderr,
                            "[lr-mac-cap] updateContentFilter failed: %s\n",
                            flt_err ? flt_err.localizedDescription.UTF8String : "none"
                        );
                        fflush(stderr);
                        ok = false;
                    } else {
                        save_excluded_ids(sess, excluded_window_ids, excluded_count);
                        filter_updated = true;
                    }
                }
            }
        }

        if (size_changed || fps_changed) {
            SCStreamConfiguration *cfg = build_stream_config(safe_w, safe_h, next_fps, sess->show_cursor);
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            __block bool cfg_ok = true;
            __block NSError *cfg_err = nil;
            [sess->stream updateConfiguration:cfg completionHandler:^(NSError *error) {
                if (error) {
                    cfg_ok = false;
                    cfg_err = error;
                }
                dispatch_semaphore_signal(sem);
            }];
            long cfg_wait = dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));
            if (cfg_wait != 0) {
                fprintf(stderr, "[lr-mac-cap] updateConfiguration failed: timeout\n");
                fflush(stderr);
                ok = false;
            } else if (!cfg_ok) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] updateConfiguration failed: %s\n",
                    cfg_err ? cfg_err.localizedDescription.UTF8String : "none"
                );
                fflush(stderr);
                ok = false;
            } else {
                sess->width = safe_w;
                sess->height = safe_h;
                sess->fps = next_fps;
            }
        }

        if ((need_restart || size_changed) && sess->sample_queue) {
            LRCaptureDelegate *del = sess->delegate;
            dispatch_sync(sess->sample_queue, ^{
                [del clearLastPixelBuffer];
            });
        }
        if (size_changed || filter_updated) {
            lr_h264_encoder_request_keyframe(sess->encoder);
        }
        return ok;
    }
}

void lr_capture_request_keyframe(LRCaptureSession *sess) {
    if (!sess || !sess->encoder) return;
    lr_h264_encoder_request_keyframe(sess->encoder);
}

bool lr_capture_set_show_cursor(LRCaptureSession *sess, bool show) {
    if (!sess) return false;
    sess->show_cursor = show;
    if (!sess->stream) return false;
    @autoreleasepool {
        SCStreamConfiguration *cfg = build_stream_config(sess->width, sess->height, sess->fps, show);
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        __block bool ok = true;
        [sess->stream updateConfiguration:cfg completionHandler:^(NSError *error) {
            if (error) ok = false;
            dispatch_semaphore_signal(sem);
        }];
        long wait_res = dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(2 * NSEC_PER_SEC)));
        return (wait_res == 0) && ok;
    }
}

bool lr_capture_set_codec(LRCaptureSession *sess, bool is_hevc) {
    if (!sess || !sess->encoder) return false;
    bool ok = lr_h264_encoder_set_codec(sess->encoder, is_hevc);
    if (ok) {
        sess->is_hevc = lr_capture_is_hevc(sess);
    }
    return ok;
}

bool lr_capture_is_hevc(LRCaptureSession *sess) {
    if (!sess || !sess->encoder) return false;
    return lr_macos_priv_encoder_is_hevc(sess->encoder);
}

void lr_capture_stop(LRCaptureSession *sess) {
    if (!sess) return;
    @autoreleasepool {
        if (sess->idle_timer) {
            dispatch_source_cancel(sess->idle_timer);
            sess->idle_timer = nil;
        }
        if (sess->stream) {
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            [sess->stream stopCaptureWithCompletionHandler:^(NSError *error) {
                (void)error;
                dispatch_semaphore_signal(sem);
            }];
            dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));
            sess->stream = nil;
        }
        // Clear encoder pointer and retained CVPixelBuffer on the serial sample queue and drain any in-flight callback.
        if (sess->sample_queue) {
            dispatch_sync(sess->sample_queue, ^{
                if (sess->delegate) {
                    sess->delegate.encoder = NULL;
                    [sess->delegate clearLastPixelBuffer];
                }
            });
        } else if (sess->delegate) {
            sess->delegate.encoder = NULL;
            [sess->delegate clearLastPixelBuffer];
        }
        sess->delegate = nil;
        if (sess->encoder) {
            lr_h264_encoder_destroy(sess->encoder);
            sess->encoder = NULL;
        }
        sess->sample_queue = nil;
        free(sess->excluded_window_ids);
        sess->excluded_window_ids = NULL;
        sess->excluded_count = 0;
        free(sess);
    }
}
