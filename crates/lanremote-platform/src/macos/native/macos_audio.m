#import "macos_internal.h"

#import <AudioToolbox/AudioToolbox.h>

// ============================================================================
// System Audio Capture (ScreenCaptureKit SCStreamOutputTypeAudio, macOS 13+)
// ============================================================================

#define LR_MAC_AUDIO_RATE 48000
#define LR_MAC_AUDIO_CHANNELS 2
#define LR_MAC_AUDIO_CHUNK_FRAMES 240
#define LR_MAC_AUDIO_RING_FRAMES 2048

static inline int16_t float_to_s16(float x) {
    if (!isfinite(x)) return 0;
    if (x > 1.0f) x = 1.0f;
    if (x < -1.0f) x = -1.0f;
    return (int16_t)(x * 32767.0f);
}

@interface LRAudioCaptureDelegate : NSObject <SCStreamOutput, SCStreamDelegate> {
    int16_t _stage[LR_MAC_AUDIO_CHUNK_FRAMES * LR_MAC_AUDIO_CHANNELS];
    size_t _stage_frames;
}
@property (nonatomic, assign) LRAudioPacketCb cb;
@property (nonatomic, assign) void *ctx;
@end

@implementation LRAudioCaptureDelegate
- (void)pushStereoFrameL:(int16_t)l R:(int16_t)r {
    _stage[_stage_frames * 2] = l;
    _stage[_stage_frames * 2 + 1] = r;
    _stage_frames++;
    if (_stage_frames >= LR_MAC_AUDIO_CHUNK_FRAMES) {
        if (self.cb) {
            self.cb(self.ctx, _stage, LR_MAC_AUDIO_CHUNK_FRAMES);
        }
        _stage_frames = 0;
    }
}

- (void)stream:(SCStream *)stream
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
        ofType:(SCStreamOutputType)type {
    (void)stream;
    if (@available(macOS 13.0, *)) {
        if (type != SCStreamOutputTypeAudio || !self.cb) return;
    } else {
        return;
    }
    if (!CMSampleBufferDataIsReady(sampleBuffer)) return;

    CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sampleBuffer);
    if (!fmt) return;
    const AudioStreamBasicDescription *asbd = CMAudioFormatDescriptionGetStreamBasicDescription(fmt);
    if (!asbd || asbd->mFormatID != kAudioFormatLinearPCM) return;

    size_t abl_size = 0;
    CMBlockBufferRef block_buf = NULL;
    // Pass NULL for blockBufferOut during the size query to avoid leaking a retained CMBlockBufferRef.
    OSStatus st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sampleBuffer,
        &abl_size,
        NULL,
        0,
        NULL,
        NULL,
        0,
        NULL
    );
    if (st != noErr || abl_size == 0) {
        return;
    }
    uint8_t stack_abl[256];
    bool abl_on_heap = (abl_size > sizeof(stack_abl));
    AudioBufferList *abl = abl_on_heap
        ? (AudioBufferList *)malloc(abl_size)
        : (AudioBufferList *)stack_abl;
    if (!abl) {
        return;
    }
    st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sampleBuffer,
        NULL,
        abl,
        abl_size,
        NULL,
        NULL,
        kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
        &block_buf
    );
    if (st == noErr) {
        CMItemCount frames = CMSampleBufferGetNumSamples(sampleBuffer);
        BOOL is_float = (asbd->mFormatFlags & kAudioFormatFlagIsFloat) != 0;
        if (is_float && asbd->mBitsPerChannel == 32 && frames > 0) {
            if (abl->mNumberBuffers >= 2 && abl->mBuffers[0].mData && abl->mBuffers[1].mData) {
                size_t avail_l = abl->mBuffers[0].mDataByteSize / sizeof(float);
                size_t avail_r = abl->mBuffers[1].mDataByteSize / sizeof(float);
                size_t safe_frames = (size_t)frames;
                if (safe_frames > avail_l) safe_frames = avail_l;
                if (safe_frames > avail_r) safe_frames = avail_r;
                const float *src_l = (const float *)abl->mBuffers[0].mData;
                const float *src_r = (const float *)abl->mBuffers[1].mData;
                for (size_t i = 0; i < safe_frames; i++) {
                    [self pushStereoFrameL:float_to_s16(src_l[i]) R:float_to_s16(src_r[i])];
                }
            } else if (abl->mNumberBuffers == 1 && abl->mBuffers[0].mData) {
                const float *src = (const float *)abl->mBuffers[0].mData;
                UInt32 ch = abl->mBuffers[0].mNumberChannels;
                if (ch >= 2) {
                    size_t avail = abl->mBuffers[0].mDataByteSize / ((size_t)ch * sizeof(float));
                    size_t safe_frames = (size_t)frames < avail ? (size_t)frames : avail;
                    for (size_t i = 0; i < safe_frames; i++) {
                        [self pushStereoFrameL:float_to_s16(src[i * ch]) R:float_to_s16(src[i * ch + 1])];
                    }
                } else if (ch == 1) {
                    size_t avail = abl->mBuffers[0].mDataByteSize / sizeof(float);
                    size_t safe_frames = (size_t)frames < avail ? (size_t)frames : avail;
                    for (size_t i = 0; i < safe_frames; i++) {
                        int16_t s = float_to_s16(src[i]);
                        [self pushStereoFrameL:s R:s];
                    }
                }
            }
        }
    }
    if (abl_on_heap) free(abl);
    if (block_buf) CFRelease(block_buf);
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    (void)stream;
    (void)error;
}
@end

struct LRAudioCaptureSession {
    SCStream *stream;
    LRAudioCaptureDelegate *delegate;
    dispatch_queue_t queue;
};

LRAudioCaptureSession *lr_audio_capture_start(
    LRAudioPacketCb cb,
    void *ctx,
    char *err_buf,
    int32_t err_buf_len
) {
    if (@available(macOS 13.0, *)) {
        @autoreleasepool {
            NSError *sc_err = nil;
            SCShareableContent *content = lr_macos_priv_fetch_shareable_content_sync(&sc_err);
            if (!content || !content.displays.firstObject) {
                lr_macos_priv_write_err(err_buf, err_buf_len, sc_err ? sc_err.localizedDescription.UTF8String : "no display for audio capture");
                return NULL;
            }
            SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:content.displays.firstObject excludingWindows:@[]];
            SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
            cfg.width = 2;
            cfg.height = 2;
            cfg.minimumFrameInterval = CMTimeMake(1, 1);
            cfg.queueDepth = 2;
            cfg.capturesAudio = YES;
            cfg.excludesCurrentProcessAudio = YES;
            cfg.sampleRate = LR_MAC_AUDIO_RATE;
            cfg.channelCount = LR_MAC_AUDIO_CHANNELS;

            LRAudioCaptureDelegate *delegate = [[LRAudioCaptureDelegate alloc] init];
            delegate.cb = cb;
            delegate.ctx = ctx;

            SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:delegate];
            dispatch_queue_t q = dispatch_queue_create("com.lanremote.audio_capture", DISPATCH_QUEUE_SERIAL);
            NSError *add_err = nil;
            if (![stream addStreamOutput:delegate type:SCStreamOutputTypeAudio sampleHandlerQueue:q error:&add_err]) {
                lr_macos_priv_write_err(err_buf, err_buf_len, add_err ? add_err.localizedDescription.UTF8String : "addStreamOutput(Audio) failed");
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
                lr_macos_priv_write_err(err_buf, err_buf_len, "SCStream audio startCapture timed out");
                [stream stopCaptureWithCompletionHandler:^(NSError *e) { (void)e; }];
                [stream removeStreamOutput:delegate type:SCStreamOutputTypeAudio error:nil];
                dispatch_sync(q, ^{
                    delegate.cb = NULL;
                });
                return NULL;
            }
            if (start_err) {
                lr_macos_priv_write_err(err_buf, err_buf_len, start_err.localizedDescription.UTF8String);
                [stream removeStreamOutput:delegate type:SCStreamOutputTypeAudio error:nil];
                dispatch_sync(q, ^{
                    delegate.cb = NULL;
                });
                return NULL;
            }

            LRAudioCaptureSession *sess = (LRAudioCaptureSession *)calloc(1, sizeof(LRAudioCaptureSession));
            if (!sess) {
                dispatch_sync(q, ^{
                    delegate.cb = NULL;
                });
                [stream stopCaptureWithCompletionHandler:^(NSError *e) { (void)e; }];
                lr_macos_priv_write_err(err_buf, err_buf_len, "Out of memory");
                return NULL;
            }
            sess->stream = stream;
            sess->delegate = delegate;
            sess->queue = q;
            return sess;
        }
    }
    lr_macos_priv_write_err(err_buf, err_buf_len, "ScreenCaptureKit audio capture requires macOS 13.0+");
    return NULL;
}

void lr_audio_capture_stop(LRAudioCaptureSession *sess) {
    if (!sess) return;
    @autoreleasepool {
        if (sess->stream) {
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            [sess->stream stopCaptureWithCompletionHandler:^(NSError *error) {
                (void)error;
                dispatch_semaphore_signal(sem);
            }];
            dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));
            sess->stream = nil;
        }
        // Clear callback pointer on the serial queue and drain any in-flight sample.
        if (sess->queue) {
            dispatch_sync(sess->queue, ^{
                if (sess->delegate) {
                    sess->delegate.cb = NULL;
                }
            });
        } else if (sess->delegate) {
            sess->delegate.cb = NULL;
        }
        sess->delegate = nil;
        sess->queue = nil;
        free(sess);
    }
}

// ============================================================================
// Low-Latency Audio Playback (AudioToolbox AudioQueueNewOutput)
// ============================================================================

#define LR_AQ_BUFFERS 3

struct LRAudioPlayer {
    AudioQueueRef queue;
    AudioQueueBufferRef buffers[LR_AQ_BUFFERS];
    pthread_mutex_t lock;
    float volume;
    bool muted;
    int16_t ring[LR_MAC_AUDIO_RING_FRAMES * LR_MAC_AUDIO_CHANNELS];
    size_t read_pos;
    size_t write_pos;
    size_t avail;
};

static void aq_output_cb(void *inUserData, AudioQueueRef inAQ, AudioQueueBufferRef inBuffer) {
    LRAudioPlayer *p = (LRAudioPlayer *)inUserData;
    int16_t *dst = (int16_t *)inBuffer->mAudioData;
    const size_t need = LR_MAC_AUDIO_CHUNK_FRAMES;
    pthread_mutex_lock(&p->lock);
    float vol = p->muted ? 0.0f : p->volume;
    size_t take = p->avail < need ? p->avail : need;
    for (size_t i = 0; i < take; i++) {
        size_t idx = (p->read_pos + i) % LR_MAC_AUDIO_RING_FRAMES;
        float l = (float)p->ring[idx * 2] * vol;
        float r = (float)p->ring[idx * 2 + 1] * vol;
        if (l > 32767.0f) l = 32767.0f;
        if (l < -32768.0f) l = -32768.0f;
        if (r > 32767.0f) r = 32767.0f;
        if (r < -32768.0f) r = -32768.0f;
        dst[i * 2] = (int16_t)l;
        dst[i * 2 + 1] = (int16_t)r;
    }
    p->read_pos = (p->read_pos + take) % LR_MAC_AUDIO_RING_FRAMES;
    p->avail -= take;
    pthread_mutex_unlock(&p->lock);

    if (take < need) {
        memset(dst + take * 2, 0, (need - take) * LR_MAC_AUDIO_CHANNELS * sizeof(int16_t));
    }
    inBuffer->mAudioDataByteSize = (UInt32)(need * LR_MAC_AUDIO_CHANNELS * sizeof(int16_t));
    AudioQueueEnqueueBuffer(inAQ, inBuffer, 0, NULL);
}

LRAudioPlayer *lr_audio_player_create(char *err_buf, int32_t err_buf_len) {
    LRAudioPlayer *p = (LRAudioPlayer *)calloc(1, sizeof(LRAudioPlayer));
    if (!p) {
        lr_macos_priv_write_err(err_buf, err_buf_len, "Out of memory");
        return NULL;
    }
    pthread_mutex_init(&p->lock, NULL);
    p->volume = 1.0f;
    p->muted = false;

    AudioStreamBasicDescription asbd;
    memset(&asbd, 0, sizeof(asbd));
    asbd.mSampleRate = LR_MAC_AUDIO_RATE;
    asbd.mFormatID = kAudioFormatLinearPCM;
    asbd.mFormatFlags = kLinearPCMFormatFlagIsSignedInteger | kLinearPCMFormatFlagIsPacked;
    asbd.mChannelsPerFrame = LR_MAC_AUDIO_CHANNELS;
    asbd.mBitsPerChannel = 16;
    asbd.mFramesPerPacket = 1;
    asbd.mBytesPerFrame = LR_MAC_AUDIO_CHANNELS * 2;
    asbd.mBytesPerPacket = asbd.mBytesPerFrame;

    OSStatus st = AudioQueueNewOutput(&asbd, aq_output_cb, p, NULL, NULL, 0, &p->queue);
    if (st != noErr || !p->queue) {
        pthread_mutex_destroy(&p->lock);
        free(p);
        lr_macos_priv_write_err(err_buf, err_buf_len, "AudioQueueNewOutput failed");
        return NULL;
    }

    const UInt32 buf_bytes = LR_MAC_AUDIO_CHUNK_FRAMES * LR_MAC_AUDIO_CHANNELS * sizeof(int16_t);
    for (int i = 0; i < LR_AQ_BUFFERS; i++) {
        st = AudioQueueAllocateBuffer(p->queue, buf_bytes, &p->buffers[i]);
        if (st != noErr || !p->buffers[i]) {
            AudioQueueDispose(p->queue, true);
            pthread_mutex_destroy(&p->lock);
            free(p);
            lr_macos_priv_write_err(err_buf, err_buf_len, "AudioQueueAllocateBuffer failed");
            return NULL;
        }
        memset(p->buffers[i]->mAudioData, 0, buf_bytes);
        p->buffers[i]->mAudioDataByteSize = buf_bytes;
        AudioQueueEnqueueBuffer(p->queue, p->buffers[i], 0, NULL);
    }
    st = AudioQueueStart(p->queue, NULL);
    if (st != noErr) {
        AudioQueueDispose(p->queue, true);
        pthread_mutex_destroy(&p->lock);
        free(p);
        lr_macos_priv_write_err(err_buf, err_buf_len, "AudioQueueStart failed");
        return NULL;
    }
    return p;
}

void lr_audio_player_push(LRAudioPlayer *player, const int16_t *pcm, size_t frames) {
    if (!player || !pcm || frames == 0) return;
    pthread_mutex_lock(&player->lock);
    const size_t max_latency_frames = 960; // 20 ms cap
    if (player->avail + frames > max_latency_frames) {
        size_t drop = (player->avail + frames) - max_latency_frames;
        if (drop > player->avail) drop = player->avail;
        player->read_pos = (player->read_pos + drop) % LR_MAC_AUDIO_RING_FRAMES;
        player->avail -= drop;
    }
    for (size_t i = 0; i < frames; i++) {
        size_t idx = (player->write_pos + i) % LR_MAC_AUDIO_RING_FRAMES;
        player->ring[idx * 2] = pcm[i * 2];
        player->ring[idx * 2 + 1] = pcm[i * 2 + 1];
    }
    player->write_pos = (player->write_pos + frames) % LR_MAC_AUDIO_RING_FRAMES;
    player->avail += frames;
    if (player->avail > LR_MAC_AUDIO_RING_FRAMES) {
        size_t over = player->avail - LR_MAC_AUDIO_RING_FRAMES;
        player->read_pos = (player->read_pos + over) % LR_MAC_AUDIO_RING_FRAMES;
        player->avail = LR_MAC_AUDIO_RING_FRAMES;
    }
    pthread_mutex_unlock(&player->lock);
}

void lr_audio_player_set_volume(LRAudioPlayer *player, float volume) {
    if (!player || !isfinite(volume)) return;
    if (volume < 0.0f) volume = 0.0f;
    if (volume > 1.5f) volume = 1.5f;
    pthread_mutex_lock(&player->lock);
    player->volume = volume;
    pthread_mutex_unlock(&player->lock);
}

void lr_audio_player_set_muted(LRAudioPlayer *player, bool muted) {
    if (!player) return;
    pthread_mutex_lock(&player->lock);
    player->muted = muted;
    pthread_mutex_unlock(&player->lock);
}

void lr_audio_player_destroy(LRAudioPlayer *player) {
    if (!player) return;
    if (player->queue) {
        AudioQueueStop(player->queue, true);
        AudioQueueDispose(player->queue, true);
        player->queue = NULL;
    }
    pthread_mutex_destroy(&player->lock);
    free(player);
}
