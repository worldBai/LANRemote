#include "win_internal.h"

#include <mmdeviceapi.h>
#include <audioclient.h>
#include <avrt.h>
#include <math.h>

static const uint32_t LR_AUDIO_RATE = 48000;
static const uint16_t LR_AUDIO_CHANNELS = 2;
static const uint32_t LR_AUDIO_CHUNK_FRAMES = 240; // 5 ms stereo frames (lossless PCM16 fits QUIC MTU)

static void fill_wfx_48k_stereo_i16(WAVEFORMATEX *wfx) {
    memset(wfx, 0, sizeof(*wfx));
    wfx->wFormatTag = WAVE_FORMAT_PCM;
    wfx->nChannels = LR_AUDIO_CHANNELS;
    wfx->nSamplesPerSec = LR_AUDIO_RATE;
    wfx->wBitsPerSample = 16;
    wfx->nBlockAlign = (WORD)(LR_AUDIO_CHANNELS * 2);
    wfx->nAvgBytesPerSec = LR_AUDIO_RATE * wfx->nBlockAlign;
    wfx->cbSize = 0;
}

// ============================================================================
// WASAPI Loopback Audio Capture (48kHz stereo i16, 240-frame chunks)
// ============================================================================

struct LRWinAudioCapture {
    LRWinAudioPacketCb cb;
    void *ctx;
    HANDLE stop_event;
    HANDLE thread;
    volatile LONG running;
};

static DWORD WINAPI audio_capture_thread(LPVOID param) {
    LRWinAudioCapture *cap = (LRWinAudioCapture *)param;
    HRESULT hr_com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);

    DWORD task_idx = 0;
    HANDLE mmcss = AvSetMmThreadCharacteristicsW(L"Pro Audio", &task_idx);

    int16_t accum[LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS];
    size_t accum_frames = 0;

    HANDLE data_event = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    WAVEFORMATEX wfx = {};
    fill_wfx_48k_stereo_i16(&wfx);

    while (InterlockedCompareExchange(&cap->running, 1, 1) == 1) {
        IMMDeviceEnumerator *enumerator = nullptr;
        IMMDevice *device = nullptr;
        IAudioClient *client = nullptr;
        IAudioCaptureClient *capture = nullptr;
        bool started = false;

        HRESULT hr = CoCreateInstance(
            __uuidof(MMDeviceEnumerator),
            nullptr,
            CLSCTX_ALL,
            __uuidof(IMMDeviceEnumerator),
            (void **)&enumerator
        );
        if (SUCCEEDED(hr)) {
            hr = enumerator->GetDefaultAudioEndpoint(eRender, eConsole, &device);
        }
        if (SUCCEEDED(hr)) {
            hr = device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, (void **)&client);
        }
        bool use_event = false;
        if (SUCCEEDED(hr)) {
            // Prefer 10 ms buffer (100-ns units); fall back to 20 ms before polling mode.
            REFERENCE_TIME buf_dur = 100000;
            DWORD base_flags = AUDCLNT_STREAMFLAGS_LOOPBACK |
                               AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM |
                               AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if (data_event) {
                ResetEvent(data_event);
                hr = client->Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    base_flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    buf_dur,
                    0,
                    &wfx,
                    nullptr
                );
                if (FAILED(hr)) {
                    // IAudioClient cannot be re-initialized in place; re-activate before retrying.
                    buf_dur = 200000;
                    SafeRelease(client);
                    hr = device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, (void **)&client);
                    if (SUCCEEDED(hr)) {
                        hr = client->Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            base_flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            buf_dur,
                            0,
                            &wfx,
                            nullptr
                        );
                    }
                }
                if (SUCCEEDED(hr)) {
                    hr = client->SetEventHandle(data_event);
                    if (SUCCEEDED(hr)) {
                        use_event = true;
                    }
                }
                if (FAILED(hr)) {
                    SafeRelease(client);
                    hr = device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, (void **)&client);
                    if (SUCCEEDED(hr)) {
                        hr = client->Initialize(AUDCLNT_SHAREMODE_SHARED, base_flags, 200000, 0, &wfx, nullptr);
                    }
                }
            } else {
                hr = client->Initialize(AUDCLNT_SHAREMODE_SHARED, base_flags, buf_dur, 0, &wfx, nullptr);
                if (FAILED(hr)) {
                    SafeRelease(client);
                    hr = device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, (void **)&client);
                    if (SUCCEEDED(hr)) {
                        hr = client->Initialize(AUDCLNT_SHAREMODE_SHARED, base_flags, 200000, 0, &wfx, nullptr);
                    }
                }
            }
        }
        if (SUCCEEDED(hr)) {
            hr = client->GetService(__uuidof(IAudioCaptureClient), (void **)&capture);
        }
        if (SUCCEEDED(hr)) {
            hr = client->Start();
            started = SUCCEEDED(hr);
        }

        if (started) {
            HANDLE waits[2] = { cap->stop_event, data_event };
            DWORD n_waits = use_event ? 2 : 1;
            DWORD wait_ms = use_event ? 30 : 5;

            while (InterlockedCompareExchange(&cap->running, 1, 1) == 1) {
                DWORD w = WaitForMultipleObjects(n_waits, waits, FALSE, wait_ms);
                if (w == WAIT_OBJECT_0) break;

                bool invalidated = false;
                UINT32 packet_frames = 0;
                while (true) {
                    HRESULT qhr = capture->GetNextPacketSize(&packet_frames);
                    if (qhr == AUDCLNT_E_DEVICE_INVALIDATED || qhr == AUDCLNT_E_SERVICE_NOT_RUNNING) {
                        invalidated = true;
                        break;
                    }
                    if (FAILED(qhr) || packet_frames == 0) {
                        break;
                    }
                    BYTE *data = nullptr;
                    UINT32 frames = 0;
                    DWORD flags = 0;
                    hr = capture->GetBuffer(&data, &frames, &flags, nullptr, nullptr);
                    if (hr == AUDCLNT_E_DEVICE_INVALIDATED || hr == AUDCLNT_E_SERVICE_NOT_RUNNING) {
                        invalidated = true;
                        break;
                    }
                    if (FAILED(hr)) break;

                    UINT32 offset = 0;
                    while (offset < frames) {
                        UINT32 space = LR_AUDIO_CHUNK_FRAMES - (UINT32)accum_frames;
                        UINT32 take = frames - offset;
                        if (take > space) take = space;

                        int16_t *dst = accum + accum_frames * LR_AUDIO_CHANNELS;
                        if ((flags & AUDCLNT_BUFFERFLAGS_SILENT) || !data) {
                            memset(dst, 0, (size_t)take * LR_AUDIO_CHANNELS * sizeof(int16_t));
                        } else {
                            const int16_t *src = ((const int16_t *)data) + offset * LR_AUDIO_CHANNELS;
                            memcpy(dst, src, (size_t)take * LR_AUDIO_CHANNELS * sizeof(int16_t));
                        }
                        accum_frames += take;
                        offset += take;

                        if (accum_frames == LR_AUDIO_CHUNK_FRAMES) {
                            if (cap->cb) {
                                cap->cb(cap->ctx, accum, LR_AUDIO_CHUNK_FRAMES);
                            }
                            accum_frames = 0;
                        }
                    }
                    capture->ReleaseBuffer(frames);
                }

                if (invalidated) break;
            }
            client->Stop();
        }

        SafeRelease(capture);
        SafeRelease(client);
        SafeRelease(device);
        SafeRelease(enumerator);

        if (InterlockedCompareExchange(&cap->running, 1, 1) == 1) {
            WaitForSingleObject(cap->stop_event, 200);
        }
    }

    if (data_event) CloseHandle(data_event);
    if (mmcss) AvRevertMmThreadCharacteristics(mmcss);
    if (SUCCEEDED(hr_com)) CoUninitialize();
    return 0;
}

LRWinAudioCapture *lr_win_audio_capture_start(LRWinAudioPacketCb cb, void *ctx) {
    if (!cb) return nullptr;
    LRWinAudioCapture *cap = (LRWinAudioCapture *)calloc(1, sizeof(LRWinAudioCapture));
    if (!cap) return nullptr;
    cap->cb = cb;
    cap->ctx = ctx;
    cap->running = 1;
    cap->stop_event = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!cap->stop_event) {
        free(cap);
        return nullptr;
    }
    cap->thread = CreateThread(nullptr, 0, audio_capture_thread, cap, 0, nullptr);
    if (!cap->thread) {
        CloseHandle(cap->stop_event);
        free(cap);
        return nullptr;
    }
    return cap;
}

bool lr_win_audio_capture_stop(LRWinAudioCapture *cap) {
    if (!cap) return true;
    InterlockedExchange(&cap->running, 0);
    if (cap->stop_event) SetEvent(cap->stop_event);
    bool joined = true;
    if (cap->thread) {
        DWORD w = WaitForSingleObject(cap->thread, 10000);
        joined = (w == WAIT_OBJECT_0);
        if (joined) {
            CloseHandle(cap->thread);
        }
    }
    if (joined) {
        if (cap->stop_event) CloseHandle(cap->stop_event);
        free(cap);
    }
    return joined;
}

// ============================================================================
// WASAPI Audio Render Player (48kHz stereo i16 ring buffer with latency cap)
// ============================================================================

static const size_t LR_PLAYER_RING_SAMPLES = 48000;      // 500 ms stereo capacity
static const size_t LR_PLAYER_MAX_LATENCY_SAMPLES = 2880; // 30 ms cap (1440 stereo frames)

struct LRWinAudioPlayer {
    SRWLOCK lock;
    int16_t ring[LR_PLAYER_RING_SAMPLES];
    size_t read_pos;
    size_t write_pos;
    size_t count;

    volatile LONG volume_milli; // 0..1000
    volatile LONG muted;
    volatile LONG running;
    HANDLE stop_event;
    HANDLE thread;
};

static size_t ring_pop_samples(LRWinAudioPlayer *p, int16_t *dst, size_t max_samples) {
    AcquireSRWLockExclusive(&p->lock);
    size_t take = p->count < max_samples ? p->count : max_samples;
    for (size_t i = 0; i < take; i++) {
        dst[i] = p->ring[p->read_pos];
        p->read_pos = (p->read_pos + 1) % LR_PLAYER_RING_SAMPLES;
    }
    p->count -= take;
    ReleaseSRWLockExclusive(&p->lock);
    return take;
}

static DWORD WINAPI audio_player_thread(LPVOID param) {
    LRWinAudioPlayer *player = (LRWinAudioPlayer *)param;
    HRESULT hr_com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);

    DWORD task_idx = 0;
    HANDLE mmcss = AvSetMmThreadCharacteristicsW(L"Pro Audio", &task_idx);

    HANDLE data_event = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    WAVEFORMATEX wfx = {};
    fill_wfx_48k_stereo_i16(&wfx);

    while (InterlockedCompareExchange(&player->running, 1, 1) == 1) {
        IMMDeviceEnumerator *enumerator = nullptr;
        IMMDevice *device = nullptr;
        IAudioClient *client = nullptr;
        IAudioRenderClient *render = nullptr;
        UINT32 buffer_frames = 0;
        bool started = false;

        HRESULT hr = CoCreateInstance(
            __uuidof(MMDeviceEnumerator),
            nullptr,
            CLSCTX_ALL,
            __uuidof(IMMDeviceEnumerator),
            (void **)&enumerator
        );
        if (SUCCEEDED(hr)) {
            hr = enumerator->GetDefaultAudioEndpoint(eRender, eConsole, &device);
        }
        if (SUCCEEDED(hr)) {
            hr = device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, (void **)&client);
        }
        bool use_event = false;
        if (SUCCEEDED(hr)) {
            // Prefer 10 ms buffer (100-ns units); fall back to 20 ms if rejected.
            REFERENCE_TIME buf_dur = 100000;
            DWORD base_flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM |
                               AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if (data_event) {
                ResetEvent(data_event);
            }
            DWORD flags = base_flags | (data_event ? AUDCLNT_STREAMFLAGS_EVENTCALLBACK : 0);
            hr = client->Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buf_dur, 0, &wfx, nullptr);
            if (FAILED(hr)) {
                SafeRelease(client);
                hr = device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, (void **)&client);
                if (SUCCEEDED(hr)) {
                    hr = client->Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 200000, 0, &wfx, nullptr);
                }
            }
            if (SUCCEEDED(hr) && data_event) {
                hr = client->SetEventHandle(data_event);
                if (SUCCEEDED(hr)) {
                    use_event = true;
                }
            }
            if (FAILED(hr) && data_event) {
                SafeRelease(client);
                hr = device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, (void **)&client);
                if (SUCCEEDED(hr)) {
                    hr = client->Initialize(AUDCLNT_SHAREMODE_SHARED, base_flags, 200000, 0, &wfx, nullptr);
                }
            }
        }
        if (SUCCEEDED(hr)) {
            hr = client->GetBufferSize(&buffer_frames);
        }
        if (SUCCEEDED(hr)) {
            hr = client->GetService(__uuidof(IAudioRenderClient), (void **)&render);
        }
        if (SUCCEEDED(hr) && buffer_frames > 0) {
            BYTE *init_buf = nullptr;
            if (SUCCEEDED(render->GetBuffer(buffer_frames, &init_buf))) {
                memset(init_buf, 0, (size_t)buffer_frames * wfx.nBlockAlign);
                render->ReleaseBuffer(buffer_frames, AUDCLNT_BUFFERFLAGS_SILENT);
            }
            hr = client->Start();
            started = SUCCEEDED(hr);
        }

        if (started) {
            HANDLE waits[2] = { player->stop_event, data_event };
            DWORD n_waits = use_event ? 2 : 1;
            DWORD wait_ms = use_event ? 10 : 4;
            while (InterlockedCompareExchange(&player->running, 1, 1) == 1) {
                DWORD w = WaitForMultipleObjects(n_waits, waits, FALSE, wait_ms);
                if (w == WAIT_OBJECT_0) break;

                UINT32 padding = 0;
                hr = client->GetCurrentPadding(&padding);
                if (hr == AUDCLNT_E_DEVICE_INVALIDATED || hr == AUDCLNT_E_SERVICE_NOT_RUNNING) break;
                if (FAILED(hr)) continue;

                if (padding >= buffer_frames) continue;
                UINT32 avail_frames = buffer_frames - padding;
                BYTE *out_buf = nullptr;
                hr = render->GetBuffer(avail_frames, &out_buf);
                if (hr == AUDCLNT_E_DEVICE_INVALIDATED || hr == AUDCLNT_E_SERVICE_NOT_RUNNING) break;
                if (FAILED(hr) || !out_buf) continue;

                size_t want_samples = (size_t)avail_frames * LR_AUDIO_CHANNELS;
                int16_t *dst = (int16_t *)out_buf;
                size_t got = ring_pop_samples(player, dst, want_samples);
                if (got < want_samples) {
                    memset(dst + got, 0, (want_samples - got) * sizeof(int16_t));
                }

                bool is_muted = InterlockedCompareExchange(&player->muted, 0, 0) != 0;
                LONG vol_milli = InterlockedCompareExchange(&player->volume_milli, 0, 0);
                if (is_muted || vol_milli <= 0) {
                    render->ReleaseBuffer(avail_frames, AUDCLNT_BUFFERFLAGS_SILENT);
                } else {
                    if (vol_milli != 1000) {
                        float gain = (float)vol_milli / 1000.0f;
                        for (size_t i = 0; i < got; i++) {
                            float s = (float)dst[i] * gain;
                            if (s > 32767.0f) s = 32767.0f;
                            if (s < -32768.0f) s = -32768.0f;
                            dst[i] = (int16_t)s;
                        }
                    }
                    render->ReleaseBuffer(avail_frames, 0);
                }
            }
            client->Stop();
        }

        SafeRelease(render);
        SafeRelease(client);
        SafeRelease(device);
        SafeRelease(enumerator);

        if (InterlockedCompareExchange(&player->running, 1, 1) == 1) {
            WaitForSingleObject(player->stop_event, 200);
        }
    }

    if (data_event) CloseHandle(data_event);
    if (mmcss) AvRevertMmThreadCharacteristics(mmcss);
    if (SUCCEEDED(hr_com)) CoUninitialize();
    return 0;
}

LRWinAudioPlayer *lr_win_audio_player_create(void) {
    LRWinAudioPlayer *p = (LRWinAudioPlayer *)calloc(1, sizeof(LRWinAudioPlayer));
    if (!p) return nullptr;
    InitializeSRWLock(&p->lock);
    p->volume_milli = 1000;
    p->muted = 0;
    p->running = 1;
    p->stop_event = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!p->stop_event) {
        free(p);
        return nullptr;
    }
    p->thread = CreateThread(nullptr, 0, audio_player_thread, p, 0, nullptr);
    if (!p->thread) {
        CloseHandle(p->stop_event);
        free(p);
        return nullptr;
    }
    return p;
}

void lr_win_audio_player_push(LRWinAudioPlayer *player, const int16_t *pcm, size_t sample_count) {
    if (!player || !pcm) return;
    sample_count &= ~(size_t)1; // Keep stereo L/R alignment.
    if (sample_count == 0) return;
    if (sample_count >= LR_PLAYER_RING_SAMPLES) {
        pcm += (sample_count - LR_PLAYER_RING_SAMPLES);
        sample_count = LR_PLAYER_RING_SAMPLES;
    }

    AcquireSRWLockExclusive(&player->lock);
    for (size_t i = 0; i < sample_count; i++) {
        player->ring[player->write_pos] = pcm[i];
        player->write_pos = (player->write_pos + 1) % LR_PLAYER_RING_SAMPLES;
        if (player->count < LR_PLAYER_RING_SAMPLES) {
            player->count++;
        } else {
            player->read_pos = (player->read_pos + 1) % LR_PLAYER_RING_SAMPLES;
        }
    }
    // Keep queued latency bounded to avoid drift over long LAN sessions.
    if (player->count > LR_PLAYER_MAX_LATENCY_SAMPLES) {
        size_t drop = (player->count - LR_PLAYER_MAX_LATENCY_SAMPLES) & ~(size_t)1;
        player->read_pos = (player->read_pos + drop) % LR_PLAYER_RING_SAMPLES;
        player->count -= drop;
    }
    ReleaseSRWLockExclusive(&player->lock);
}

void lr_win_audio_player_set_volume(LRWinAudioPlayer *player, float volume) {
    if (!player) return;
    if (!(volume >= 0.0f)) volume = 0.0f;
    if (volume > 2.0f) volume = 2.0f;
    InterlockedExchange(&player->volume_milli, (LONG)(volume * 1000.0f + 0.5f));
}

void lr_win_audio_player_set_muted(LRWinAudioPlayer *player, bool muted) {
    if (!player) return;
    InterlockedExchange(&player->muted, muted ? 1 : 0);
}

void lr_win_audio_player_destroy(LRWinAudioPlayer *player) {
    if (!player) return;
    InterlockedExchange(&player->running, 0);
    if (player->stop_event) SetEvent(player->stop_event);
    bool joined = true;
    if (player->thread) {
        DWORD w = WaitForSingleObject(player->thread, 10000);
        joined = (w == WAIT_OBJECT_0);
        if (joined) {
            CloseHandle(player->thread);
        }
    }
    if (joined) {
        if (player->stop_event) CloseHandle(player->stop_event);
        free(player);
    }
}
