package com.lanremote.app.media

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack

/**
 * Low-latency 48 kHz stereo PCM16 `AudioTrack` player for remote game/desktop audio.
 */
class LowLatencyAudioPlayer {
    @Volatile
    private var muted = false

    @Volatile
    private var volume = 1.0f

    private var track: AudioTrack? = null

    @Synchronized
    private fun ensureTrack(): AudioTrack? {
        track?.let { return it }
        val sampleRate = 48_000
        val minBuf = AudioTrack.getMinBufferSize(
            sampleRate,
            AudioFormat.CHANNEL_OUT_STEREO,
            AudioFormat.ENCODING_PCM_16BIT,
        ).coerceAtLeast(1920 * 2)
        val built = try {
            AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_GAME)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build(),
                )
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(sampleRate)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                        .build(),
                )
                .setBufferSizeInBytes(minBuf)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                .build()
                .also {
                    it.setVolume(if (muted) 0f else volume.coerceIn(0f, 1.0f))
                    it.play()
                }
        } catch (_: Exception) {
            null
        }
        track = built
        return built
    }

    fun pushPcm(pcm: ShortArray) {
        if (muted || pcm.isEmpty()) return
        val t = ensureTrack() ?: return
        try {
            t.write(pcm, 0, pcm.size, AudioTrack.WRITE_NON_BLOCKING)
        } catch (_: Exception) {
        }
    }

    fun setVolume(v: Float) {
        volume = v.coerceIn(0f, 1.5f)
        track?.setVolume(if (muted) 0f else volume.coerceIn(0f, 1.0f))
    }

    fun setMuted(m: Boolean) {
        muted = m
        track?.setVolume(if (m) 0f else volume.coerceIn(0f, 1.0f))
    }

    @Synchronized
    fun release() {
        track?.let {
            try {
                it.stop()
            } catch (_: Exception) {
            }
            try {
                it.release()
            } catch (_: Exception) {
            }
        }
        track = null
    }
}
