#define _GNU_SOURCE
#include "linux_internal.h"

// ============================================================================
// Low-Latency Audio Capture & Playback (libpulse-simple.so.0 via dlopen)
// ============================================================================

#define LR_AUDIO_RATE 48000
#define LR_AUDIO_CHANNELS 2
#define LR_AUDIO_CHUNK_FRAMES 240
#define LR_AUDIO_RING_FRAMES 2048

typedef struct {
    int format;
    uint32_t rate;
    uint8_t channels;
} LRPaSampleSpec;

typedef struct {
    uint32_t maxlength;
    uint32_t tlength;
    uint32_t prebuf;
    uint32_t minreq;
    uint32_t fragsize;
} LRPaBufferAttr;

typedef void *(*PaSimpleNewFn)(
    const char *server,
    const char *name,
    int dir,
    const char *dev,
    const char *stream_name,
    const LRPaSampleSpec *ss,
    const void *map,
    const LRPaBufferAttr *attr,
    int *error
);
typedef int (*PaSimpleReadFn)(void *s, void *data, size_t bytes, int *error);
typedef int (*PaSimpleWriteFn)(void *s, const void *data, size_t bytes, int *error);
typedef void (*PaSimpleFreeFn)(void *s);

static pthread_mutex_t g_pa_load_mutex = PTHREAD_MUTEX_INITIALIZER;
static void *g_pa_handle = NULL;
static PaSimpleNewFn g_pa_new = NULL;
static PaSimpleReadFn g_pa_read = NULL;
static PaSimpleWriteFn g_pa_write = NULL;
static PaSimpleFreeFn g_pa_free = NULL;

static bool ensure_pulse_loaded(void) {
    pthread_mutex_lock(&g_pa_load_mutex);
    if (g_pa_new && g_pa_read && g_pa_write && g_pa_free) {
        pthread_mutex_unlock(&g_pa_load_mutex);
        return true;
    }
    lr_linux_ensure_runtime_env();
    g_pa_handle = dlopen("libpulse-simple.so.0", RTLD_LAZY);
    if (g_pa_handle) {
        g_pa_new = (PaSimpleNewFn)dlsym(g_pa_handle, "pa_simple_new");
        g_pa_read = (PaSimpleReadFn)dlsym(g_pa_handle, "pa_simple_read");
        g_pa_write = (PaSimpleWriteFn)dlsym(g_pa_handle, "pa_simple_write");
        g_pa_free = (PaSimpleFreeFn)dlsym(g_pa_handle, "pa_simple_free");
    }
    bool ok = (g_pa_new && g_pa_read && g_pa_write && g_pa_free);
    pthread_mutex_unlock(&g_pa_load_mutex);
    return ok;
}

// Async PulseAudio capture (libpulse.so.0 via dlopen) so stop never hangs in pa_simple_read.
#define LR_PA_CONTEXT_READY 4
#define LR_PA_CONTEXT_FAILED 5
#define LR_PA_CONTEXT_TERMINATED 6
#define LR_PA_STREAM_READY 2
#define LR_PA_STREAM_FAILED 3
#define LR_PA_STREAM_TERMINATED 4
#define LR_PA_STREAM_ADJUST_LATENCY 0x2000

typedef void (*PaNotifyCb)(void *obj, void *userdata);
typedef void (*PaStreamReadCb)(void *stream, size_t nbytes, void *userdata);

typedef struct {
    void *handle;
    void *(*mainloop_new)(void);
    void (*mainloop_free)(void *m);
    int (*mainloop_start)(void *m);
    void (*mainloop_stop)(void *m);
    void (*mainloop_lock)(void *m);
    void (*mainloop_unlock)(void *m);
    void (*mainloop_wait)(void *m);
    void (*mainloop_signal)(void *m, int wait_for_accept);
    void *(*mainloop_get_api)(void *m);
    void *(*context_new)(void *api, const char *name);
    void (*context_unref)(void *c);
    void (*context_set_state_callback)(void *c, PaNotifyCb cb, void *userdata);
    int (*context_connect)(void *c, const char *server, int flags, const void *api);
    void (*context_disconnect)(void *c);
    int (*context_get_state)(void *c);
    void *(*stream_new)(void *c, const char *name, const LRPaSampleSpec *ss, const void *map);
    void (*stream_unref)(void *s);
    void (*stream_set_state_callback)(void *s, PaNotifyCb cb, void *userdata);
    void (*stream_set_read_callback)(void *s, PaStreamReadCb cb, void *userdata);
    void (*stream_set_write_callback)(void *s, void (*cb)(void *, size_t, void *), void *userdata);
    int (*stream_connect_record)(void *s, const char *dev, const LRPaBufferAttr *attr, int flags);
    int (*stream_connect_playback)(void *s, const char *dev, const LRPaBufferAttr *attr, int flags, const void *vol, void *sync_stream);
    int (*stream_write)(void *s, const void *data, size_t nbytes, void (*free_cb)(void *), int64_t offset, int seek);
    size_t (*stream_writable_size)(void *s);
    int (*stream_disconnect)(void *s);
    int (*stream_get_state)(void *s);
    int (*stream_peek)(void *s, const void **data, size_t *nbytes);
    int (*stream_drop)(void *s);
    bool loaded;
} LRPaAsyncApi;

static pthread_mutex_t g_pa_async_mutex = PTHREAD_MUTEX_INITIALIZER;
static LRPaAsyncApi g_pa_async = {0};

static bool ensure_pulse_async_loaded(void) {
    pthread_mutex_lock(&g_pa_async_mutex);
    if (g_pa_async.loaded) {
        pthread_mutex_unlock(&g_pa_async_mutex);
        return true;
    }
    lr_linux_ensure_runtime_env();
    void *h = dlopen("libpulse.so.0", RTLD_LAZY);
    if (h) {
        g_pa_async.handle = h;
        g_pa_async.mainloop_new = dlsym(h, "pa_threaded_mainloop_new");
        g_pa_async.mainloop_free = dlsym(h, "pa_threaded_mainloop_free");
        g_pa_async.mainloop_start = dlsym(h, "pa_threaded_mainloop_start");
        g_pa_async.mainloop_stop = dlsym(h, "pa_threaded_mainloop_stop");
        g_pa_async.mainloop_lock = dlsym(h, "pa_threaded_mainloop_lock");
        g_pa_async.mainloop_unlock = dlsym(h, "pa_threaded_mainloop_unlock");
        g_pa_async.mainloop_wait = dlsym(h, "pa_threaded_mainloop_wait");
        g_pa_async.mainloop_signal = dlsym(h, "pa_threaded_mainloop_signal");
        g_pa_async.mainloop_get_api = dlsym(h, "pa_threaded_mainloop_get_api");
        g_pa_async.context_new = dlsym(h, "pa_context_new");
        g_pa_async.context_unref = dlsym(h, "pa_context_unref");
        g_pa_async.context_set_state_callback = dlsym(h, "pa_context_set_state_callback");
        g_pa_async.context_connect = dlsym(h, "pa_context_connect");
        g_pa_async.context_disconnect = dlsym(h, "pa_context_disconnect");
        g_pa_async.context_get_state = dlsym(h, "pa_context_get_state");
        g_pa_async.stream_new = dlsym(h, "pa_stream_new");
        g_pa_async.stream_unref = dlsym(h, "pa_stream_unref");
        g_pa_async.stream_set_state_callback = dlsym(h, "pa_stream_set_state_callback");
        g_pa_async.stream_set_read_callback = dlsym(h, "pa_stream_set_read_callback");
        g_pa_async.stream_set_write_callback = dlsym(h, "pa_stream_set_write_callback");
        g_pa_async.stream_connect_record = dlsym(h, "pa_stream_connect_record");
        g_pa_async.stream_connect_playback = dlsym(h, "pa_stream_connect_playback");
        g_pa_async.stream_write = dlsym(h, "pa_stream_write");
        g_pa_async.stream_writable_size = dlsym(h, "pa_stream_writable_size");
        g_pa_async.stream_disconnect = dlsym(h, "pa_stream_disconnect");
        g_pa_async.stream_get_state = dlsym(h, "pa_stream_get_state");
        g_pa_async.stream_peek = dlsym(h, "pa_stream_peek");
        g_pa_async.stream_drop = dlsym(h, "pa_stream_drop");
        g_pa_async.loaded = g_pa_async.mainloop_new && g_pa_async.mainloop_free &&
            g_pa_async.mainloop_start && g_pa_async.mainloop_stop &&
            g_pa_async.mainloop_lock && g_pa_async.mainloop_unlock &&
            g_pa_async.mainloop_wait && g_pa_async.mainloop_signal &&
            g_pa_async.mainloop_get_api && g_pa_async.context_new &&
            g_pa_async.context_unref && g_pa_async.context_set_state_callback &&
            g_pa_async.context_connect && g_pa_async.context_disconnect &&
            g_pa_async.context_get_state && g_pa_async.stream_new &&
            g_pa_async.stream_unref && g_pa_async.stream_set_state_callback &&
            g_pa_async.stream_set_read_callback && g_pa_async.stream_connect_record &&
            g_pa_async.stream_disconnect && g_pa_async.stream_get_state &&
            g_pa_async.stream_peek && g_pa_async.stream_drop;
    }
    bool ok = g_pa_async.loaded;
    pthread_mutex_unlock(&g_pa_async_mutex);
    return ok;
}

struct LRLinuxAudioCapture {
    void *ml;
    void *pa_ctx;
    void *stream;
    bool running;
    LRLinuxAudioPacketCb cb;
    void *ctx;
    int16_t accum[LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS];
    size_t accum_samples;
};

static void pa_cap_state_cb(void *obj, void *userdata) {
    (void)obj;
    LRLinuxAudioCapture *cap = (LRLinuxAudioCapture *)userdata;
    if (cap && cap->ml) {
        g_pa_async.mainloop_signal(cap->ml, 0);
    }
}

static void pa_cap_read_cb(void *stream, size_t nbytes, void *userdata) {
    (void)nbytes;
    LRLinuxAudioCapture *cap = (LRLinuxAudioCapture *)userdata;
    if (!cap || !__atomic_load_n(&cap->running, __ATOMIC_ACQUIRE)) return;

    while (__atomic_load_n(&cap->running, __ATOMIC_ACQUIRE)) {
        const void *data = NULL;
        size_t avail = 0;
        if (g_pa_async.stream_peek(stream, &data, &avail) < 0 || avail == 0) {
            break;
        }
        if (data && cap->cb) {
            const int16_t *samples = (const int16_t *)data;
            size_t count = avail / sizeof(int16_t);
            const size_t chunk_samples = LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS;
            size_t off = 0;
            while (off < count) {
                size_t need = chunk_samples - cap->accum_samples;
                size_t take = (count - off) < need ? (count - off) : need;
                memcpy(cap->accum + cap->accum_samples, samples + off, take * sizeof(int16_t));
                cap->accum_samples += take;
                off += take;
                if (cap->accum_samples == chunk_samples) {
                    cap->cb(cap->ctx, cap->accum, LR_AUDIO_CHUNK_FRAMES);
                    cap->accum_samples = 0;
                }
            }
        }
        (void)g_pa_async.stream_drop(stream);
    }
}

LRLinuxAudioCapture *lr_linux_audio_capture_start(
    LRLinuxAudioPacketCb cb,
    void *ctx,
    char *err_buf,
    int32_t err_buf_len
) {
    if (!ensure_pulse_async_loaded()) {
        lr_linux_priv_write_err(err_buf, err_buf_len, "libpulse.so.0 not available");
        return NULL;
    }
    LRLinuxAudioCapture *cap = (LRLinuxAudioCapture *)calloc(1, sizeof(LRLinuxAudioCapture));
    if (!cap) {
        lr_linux_priv_write_err(err_buf, err_buf_len, "Out of memory");
        return NULL;
    }
    cap->cb = cb;
    cap->ctx = ctx;
    cap->running = true;

    cap->ml = g_pa_async.mainloop_new();
    if (!cap->ml || g_pa_async.mainloop_start(cap->ml) < 0) {
        if (cap->ml) g_pa_async.mainloop_free(cap->ml);
        free(cap);
        lr_linux_priv_write_err(err_buf, err_buf_len, "PulseAudio mainloop start failed");
        return NULL;
    }

    g_pa_async.mainloop_lock(cap->ml);
    cap->pa_ctx = g_pa_async.context_new(g_pa_async.mainloop_get_api(cap->ml), "LANRemote");
    if (!cap->pa_ctx) {
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        lr_linux_priv_write_err(err_buf, err_buf_len, "PulseAudio context creation failed");
        return NULL;
    }
    g_pa_async.context_set_state_callback(cap->pa_ctx, pa_cap_state_cb, cap);
    if (g_pa_async.context_connect(cap->pa_ctx, NULL, 0, NULL) < 0) {
        g_pa_async.context_unref(cap->pa_ctx);
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        lr_linux_priv_write_err(err_buf, err_buf_len, "PulseAudio context connect failed");
        return NULL;
    }
    int cstate = g_pa_async.context_get_state(cap->pa_ctx);
    while (cstate != LR_PA_CONTEXT_READY &&
           cstate != LR_PA_CONTEXT_FAILED &&
           cstate != LR_PA_CONTEXT_TERMINATED) {
        g_pa_async.mainloop_wait(cap->ml);
        cstate = g_pa_async.context_get_state(cap->pa_ctx);
    }
    if (cstate != LR_PA_CONTEXT_READY) {
        g_pa_async.context_disconnect(cap->pa_ctx);
        g_pa_async.context_unref(cap->pa_ctx);
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        lr_linux_priv_write_err(err_buf, err_buf_len, "PulseAudio context not ready");
        return NULL;
    }

    LRPaSampleSpec ss = {3 /* PA_SAMPLE_S16LE */, LR_AUDIO_RATE, LR_AUDIO_CHANNELS};
    LRPaBufferAttr attr;
    attr.maxlength = (uint32_t)-1;
    attr.tlength = (uint32_t)-1;
    attr.prebuf = (uint32_t)-1;
    attr.minreq = (uint32_t)-1;
    attr.fragsize = LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS * 2;
    cap->stream = g_pa_async.stream_new(cap->pa_ctx, "Desktop Audio", &ss, NULL);
    if (!cap->stream) {
        g_pa_async.context_disconnect(cap->pa_ctx);
        g_pa_async.context_unref(cap->pa_ctx);
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        lr_linux_priv_write_err(err_buf, err_buf_len, "PulseAudio stream creation failed");
        return NULL;
    }
    g_pa_async.stream_set_state_callback(cap->stream, pa_cap_state_cb, cap);
    g_pa_async.stream_set_read_callback(cap->stream, pa_cap_read_cb, cap);
    if (g_pa_async.stream_connect_record(cap->stream, "@DEFAULT_MONITOR@", &attr, LR_PA_STREAM_ADJUST_LATENCY) < 0) {
        g_pa_async.stream_unref(cap->stream);
        g_pa_async.context_disconnect(cap->pa_ctx);
        g_pa_async.context_unref(cap->pa_ctx);
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        lr_linux_priv_write_err(err_buf, err_buf_len, "PulseAudio monitor open failed");
        return NULL;
    }
    int sstate = g_pa_async.stream_get_state(cap->stream);
    while (sstate != LR_PA_STREAM_READY &&
           sstate != LR_PA_STREAM_FAILED &&
           sstate != LR_PA_STREAM_TERMINATED) {
        g_pa_async.mainloop_wait(cap->ml);
        sstate = g_pa_async.stream_get_state(cap->stream);
    }
    if (sstate != LR_PA_STREAM_READY) {
        g_pa_async.stream_disconnect(cap->stream);
        g_pa_async.stream_unref(cap->stream);
        g_pa_async.context_disconnect(cap->pa_ctx);
        g_pa_async.context_unref(cap->pa_ctx);
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        lr_linux_priv_write_err(err_buf, err_buf_len, "PulseAudio monitor stream failed");
        return NULL;
    }
    g_pa_async.mainloop_unlock(cap->ml);
    return cap;
}

void lr_linux_audio_capture_stop(LRLinuxAudioCapture *sess) {
    if (!sess) return;
    __atomic_store_n(&sess->running, false, __ATOMIC_SEQ_CST);
    if (sess->ml) {
        g_pa_async.mainloop_lock(sess->ml);
        if (sess->stream) {
            g_pa_async.stream_set_read_callback(sess->stream, NULL, NULL);
            g_pa_async.stream_set_state_callback(sess->stream, NULL, NULL);
            g_pa_async.stream_disconnect(sess->stream);
            g_pa_async.stream_unref(sess->stream);
            sess->stream = NULL;
        }
        if (sess->pa_ctx) {
            g_pa_async.context_set_state_callback(sess->pa_ctx, NULL, NULL);
            g_pa_async.context_disconnect(sess->pa_ctx);
            g_pa_async.context_unref(sess->pa_ctx);
            sess->pa_ctx = NULL;
        }
        g_pa_async.mainloop_unlock(sess->ml);
        g_pa_async.mainloop_stop(sess->ml);
        g_pa_async.mainloop_free(sess->ml);
        sess->ml = NULL;
    }
    free(sess);
}

struct LRLinuxAudioPlayer {
    void *pa;
    void *ml;
    void *pa_ctx;
    void *stream;
    bool use_async;
    pthread_t thread;
    pthread_mutex_t lock;
    pthread_cond_t cond;
    bool running;
    float volume;
    bool muted;
    int16_t ring[LR_AUDIO_RING_FRAMES * LR_AUDIO_CHANNELS];
    size_t read_pos;
    size_t write_pos;
    size_t avail;
};

static void pa_play_state_cb(void *obj, void *userdata) {
    (void)obj;
    LRLinuxAudioPlayer *p = (LRLinuxAudioPlayer *)userdata;
    if (p && p->ml) {
        g_pa_async.mainloop_signal(p->ml, 0);
    }
}

static void pa_play_write_cb(void *stream, size_t nbytes, void *userdata) {
    LRLinuxAudioPlayer *p = (LRLinuxAudioPlayer *)userdata;
    if (!p || !stream || nbytes == 0) return;
    size_t max_frames = nbytes / (LR_AUDIO_CHANNELS * sizeof(int16_t));
    if (max_frames == 0) return;
    if (max_frames > 1920) max_frames = 1920;
    int16_t chunk[1920 * LR_AUDIO_CHANNELS];
    pthread_mutex_lock(&p->lock);
    float vol = p->muted ? 0.0f : p->volume;
    size_t take = p->avail < max_frames ? p->avail : max_frames;
    for (size_t i = 0; i < take; i++) {
        size_t idx = (p->read_pos + i) % LR_AUDIO_RING_FRAMES;
        float l = (float)p->ring[idx * 2] * vol;
        float r = (float)p->ring[idx * 2 + 1] * vol;
        if (l > 32767.0f) l = 32767.0f;
        if (l < -32768.0f) l = -32768.0f;
        if (r > 32767.0f) r = 32767.0f;
        if (r < -32768.0f) r = -32768.0f;
        chunk[i * 2] = (int16_t)l;
        chunk[i * 2 + 1] = (int16_t)r;
    }
    p->read_pos = (p->read_pos + take) % LR_AUDIO_RING_FRAMES;
    p->avail -= take;
    pthread_mutex_unlock(&p->lock);
    if (take < max_frames) {
        size_t sil = max_frames - take;
        if (sil > LR_AUDIO_CHUNK_FRAMES) sil = LR_AUDIO_CHUNK_FRAMES;
        memset(chunk + take * 2, 0, sil * LR_AUDIO_CHANNELS * sizeof(int16_t));
        take += sil;
    }
    if (take > 0) {
        g_pa_async.stream_write(stream, chunk, take * LR_AUDIO_CHANNELS * sizeof(int16_t), NULL, 0, 0 /* PA_SEEK_RELATIVE */);
    }
}

static void *audio_player_thread_fn(void *arg) {
    LRLinuxAudioPlayer *p = (LRLinuxAudioPlayer *)arg;
    int16_t chunk[LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS];
    while (true) {
        pthread_mutex_lock(&p->lock);
        while (p->running && p->avail < LR_AUDIO_CHUNK_FRAMES) {
            struct timespec ts;
            clock_gettime(CLOCK_REALTIME, &ts);
            ts.tv_nsec += 5000000L;
            if (ts.tv_nsec >= 1000000000L) {
                ts.tv_sec += 1;
                ts.tv_nsec -= 1000000000L;
            }
            pthread_cond_timedwait(&p->cond, &p->lock, &ts);
        }
        if (!p->running) {
            pthread_mutex_unlock(&p->lock);
            break;
        }
        float vol = p->muted ? 0.0f : p->volume;
        size_t take = p->avail < LR_AUDIO_CHUNK_FRAMES ? p->avail : LR_AUDIO_CHUNK_FRAMES;
        for (size_t i = 0; i < take; i++) {
            size_t idx = (p->read_pos + i) % LR_AUDIO_RING_FRAMES;
            float l = (float)p->ring[idx * 2] * vol;
            float r = (float)p->ring[idx * 2 + 1] * vol;
            if (l > 32767.0f) l = 32767.0f;
            if (l < -32768.0f) l = -32768.0f;
            if (r > 32767.0f) r = 32767.0f;
            if (r < -32768.0f) r = -32768.0f;
            chunk[i * 2] = (int16_t)l;
            chunk[i * 2 + 1] = (int16_t)r;
        }
        p->read_pos = (p->read_pos + take) % LR_AUDIO_RING_FRAMES;
        p->avail -= take;
        pthread_mutex_unlock(&p->lock);
        if (take > 0) {
            int err = 0;
            g_pa_write(p->pa, chunk, take * LR_AUDIO_CHANNELS * 2, &err);
        }
    }
    return NULL;
}

LRLinuxAudioPlayer *lr_linux_audio_player_create(char *err_buf, int32_t err_buf_len) {
    // Prefer async libpulse playback with PA_STREAM_ADJUST_LATENCY (pa_simple ignores this flag).
    if (ensure_pulse_async_loaded() && g_pa_async.stream_connect_playback &&
        g_pa_async.stream_write && g_pa_async.stream_set_write_callback) {
        {
            LRLinuxAudioPlayer *p = (LRLinuxAudioPlayer *)calloc(1, sizeof(LRLinuxAudioPlayer));
            if (p) {
                p->volume = 1.0f;
                p->muted = false;
                pthread_mutex_init(&p->lock, NULL);
                pthread_cond_init(&p->cond, NULL);
                p->ml = g_pa_async.mainloop_new();
                if (p->ml && g_pa_async.mainloop_start(p->ml) >= 0) {
                    g_pa_async.mainloop_lock(p->ml);
                    p->pa_ctx = g_pa_async.context_new(g_pa_async.mainloop_get_api(p->ml), "LANRemote");
                    if (p->pa_ctx) {
                        g_pa_async.context_set_state_callback(p->pa_ctx, pa_play_state_cb, p);
                        if (g_pa_async.context_connect(p->pa_ctx, NULL, 0, NULL) >= 0) {
                            int cstate = g_pa_async.context_get_state(p->pa_ctx);
                            while (cstate != 4 /* READY */ && cstate != 5 /* FAILED */ && cstate != 6 /* TERMINATED */) {
                                g_pa_async.mainloop_wait(p->ml);
                                cstate = g_pa_async.context_get_state(p->pa_ctx);
                            }
                            if (cstate == 4) {
                                LRPaSampleSpec ss = {3 /* PA_SAMPLE_S16LE */, LR_AUDIO_RATE, LR_AUDIO_CHANNELS};
                                LRPaBufferAttr attr;
                                attr.maxlength = (uint32_t)-1;
                                attr.tlength = 480 * LR_AUDIO_CHANNELS * 2;
                                attr.prebuf = 240 * LR_AUDIO_CHANNELS * 2;
                                attr.minreq = LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS * 2;
                                attr.fragsize = (uint32_t)-1;
                                p->stream = g_pa_async.stream_new(p->pa_ctx, "Remote Audio", &ss, NULL);
                                if (p->stream) {
                                    g_pa_async.stream_set_state_callback(p->stream, pa_play_state_cb, p);
                                    g_pa_async.stream_set_write_callback(p->stream, pa_play_write_cb, p);
                                    if (g_pa_async.stream_connect_playback(p->stream, NULL, &attr, LR_PA_STREAM_ADJUST_LATENCY, NULL, NULL) >= 0) {
                                        int sstate = g_pa_async.stream_get_state(p->stream);
                                        while (sstate != 2 /* READY */ && sstate != 3 /* FAILED */ && sstate != 4 /* TERMINATED */) {
                                            g_pa_async.mainloop_wait(p->ml);
                                            sstate = g_pa_async.stream_get_state(p->stream);
                                        }
                                        if (sstate == 2) {
                                            p->use_async = true;
                                            p->running = true;
                                            g_pa_async.mainloop_unlock(p->ml);
                                            return p;
                                        }
                                    }
                                    g_pa_async.stream_set_state_callback(p->stream, NULL, NULL);
                                    g_pa_async.stream_set_write_callback(p->stream, NULL, NULL);
                                    g_pa_async.stream_disconnect(p->stream);
                                    g_pa_async.stream_unref(p->stream);
                                    p->stream = NULL;
                                }
                            }
                            g_pa_async.context_set_state_callback(p->pa_ctx, NULL, NULL);
                            g_pa_async.context_disconnect(p->pa_ctx);
                        }
                        g_pa_async.context_unref(p->pa_ctx);
                        p->pa_ctx = NULL;
                    }
                    g_pa_async.mainloop_unlock(p->ml);
                    g_pa_async.mainloop_stop(p->ml);
                }
                if (p->ml) g_pa_async.mainloop_free(p->ml);
                pthread_cond_destroy(&p->cond);
                pthread_mutex_destroy(&p->lock);
                free(p);
            }
        }
    }
    if (!ensure_pulse_loaded()) {
        lr_linux_priv_write_err(err_buf, err_buf_len, "libpulse-simple.so.0 not available");
        return NULL;
    }
    LRPaSampleSpec ss = {3 /* PA_SAMPLE_S16LE */, LR_AUDIO_RATE, LR_AUDIO_CHANNELS};
    LRPaBufferAttr attr;
    attr.maxlength = (uint32_t)-1;
    attr.tlength = 480 * LR_AUDIO_CHANNELS * 2;
    attr.prebuf = 240 * LR_AUDIO_CHANNELS * 2;
    attr.minreq = LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS * 2;
    attr.fragsize = (uint32_t)-1;
    int err = 0;
    void *pa = g_pa_new(
        NULL,
        "LANRemote",
        1 /* PA_STREAM_PLAYBACK */,
        NULL,
        "Remote Audio",
        &ss,
        NULL,
        &attr,
        &err
    );
    if (!pa) {
        char msg[128];
        snprintf(msg, sizeof(msg), "PulseAudio playback open failed (err=%d)", err);
        lr_linux_priv_write_err(err_buf, err_buf_len, msg);
        return NULL;
    }
    LRLinuxAudioPlayer *p = (LRLinuxAudioPlayer *)calloc(1, sizeof(LRLinuxAudioPlayer));
    if (!p) {
        g_pa_free(pa);
        lr_linux_priv_write_err(err_buf, err_buf_len, "Out of memory");
        return NULL;
    }
    p->pa = pa;
    p->running = true;
    p->volume = 1.0f;
    p->muted = false;
    pthread_mutex_init(&p->lock, NULL);
    pthread_cond_init(&p->cond, NULL);
    if (pthread_create(&p->thread, NULL, audio_player_thread_fn, p) != 0) {
        pthread_cond_destroy(&p->cond);
        pthread_mutex_destroy(&p->lock);
        g_pa_free(pa);
        free(p);
        lr_linux_priv_write_err(err_buf, err_buf_len, "Failed to spawn audio player thread");
        return NULL;
    }
    return p;
}

void lr_linux_audio_player_push(LRLinuxAudioPlayer *player, const int16_t *pcm, size_t frames) {
    if (!player || !pcm || frames == 0) return;
    pthread_mutex_lock(&player->lock);
    const size_t max_latency_frames = 960; // 20 ms cap
    if (player->avail + frames > max_latency_frames) {
        size_t drop = (player->avail + frames) - max_latency_frames;
        if (drop > player->avail) drop = player->avail;
        player->read_pos = (player->read_pos + drop) % LR_AUDIO_RING_FRAMES;
        player->avail -= drop;
    }
    for (size_t i = 0; i < frames; i++) {
        size_t idx = (player->write_pos + i) % LR_AUDIO_RING_FRAMES;
        player->ring[idx * 2] = pcm[i * 2];
        player->ring[idx * 2 + 1] = pcm[i * 2 + 1];
    }
    player->write_pos = (player->write_pos + frames) % LR_AUDIO_RING_FRAMES;
    player->avail += frames;
    if (player->avail > LR_AUDIO_RING_FRAMES) {
        size_t over = player->avail - LR_AUDIO_RING_FRAMES;
        player->read_pos = (player->read_pos + over) % LR_AUDIO_RING_FRAMES;
        player->avail = LR_AUDIO_RING_FRAMES;
    }
    pthread_cond_signal(&player->cond);
    pthread_mutex_unlock(&player->lock);
}

void lr_linux_audio_player_set_volume(LRLinuxAudioPlayer *player, float volume) {
    if (!player || !isfinite(volume)) return;
    if (volume < 0.0f) volume = 0.0f;
    if (volume > 1.5f) volume = 1.5f;
    pthread_mutex_lock(&player->lock);
    player->volume = volume;
    pthread_mutex_unlock(&player->lock);
}

void lr_linux_audio_player_set_muted(LRLinuxAudioPlayer *player, bool muted) {
    if (!player) return;
    pthread_mutex_lock(&player->lock);
    player->muted = muted;
    pthread_mutex_unlock(&player->lock);
}

void lr_linux_audio_player_destroy(LRLinuxAudioPlayer *player) {
    if (!player) return;
    if (player->use_async) {
        if (player->ml) {
            g_pa_async.mainloop_lock(player->ml);
            if (player->stream) {
                if (g_pa_async.stream_set_write_callback) g_pa_async.stream_set_write_callback(player->stream, NULL, NULL);
                g_pa_async.stream_set_state_callback(player->stream, NULL, NULL);
                g_pa_async.stream_disconnect(player->stream);
                g_pa_async.stream_unref(player->stream);
                player->stream = NULL;
            }
            if (player->pa_ctx) {
                g_pa_async.context_set_state_callback(player->pa_ctx, NULL, NULL);
                g_pa_async.context_disconnect(player->pa_ctx);
                g_pa_async.context_unref(player->pa_ctx);
                player->pa_ctx = NULL;
            }
            g_pa_async.mainloop_unlock(player->ml);
            g_pa_async.mainloop_stop(player->ml);
            g_pa_async.mainloop_free(player->ml);
            player->ml = NULL;
        }
        pthread_cond_destroy(&player->cond);
        pthread_mutex_destroy(&player->lock);
        free(player);
        return;
    }
    pthread_mutex_lock(&player->lock);
    player->running = false;
    pthread_cond_signal(&player->cond);
    pthread_mutex_unlock(&player->lock);
    pthread_join(player->thread, NULL);
    pthread_cond_destroy(&player->cond);
    pthread_mutex_destroy(&player->lock);
    if (player->pa) {
        g_pa_free(player->pa);
        player->pa = NULL;
    }
    free(player);
}

