package com.lanremote.app.media

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import java.nio.ByteBuffer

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
        ).coerceAtLeast(960 * 2)
        val built = try {
            val t = AudioTrack.Builder()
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
            try {
                t.setVolume(if (muted) 0f else volume.coerceIn(0f, 1.0f))
                t.play()
                t
            } catch (_: Exception) {
                runCatching { t.release() }
                null
            }
        } catch (_: Exception) {
            null
        }
        track = built
        return built
    }

    @Synchronized
    fun pushPcm(pcm: ShortArray) {
        if (muted || pcm.isEmpty()) return
        val t = ensureTrack() ?: return
        try {
            val written = t.write(pcm, 0, pcm.size, AudioTrack.WRITE_NON_BLOCKING)
            if (written == AudioTrack.ERROR_DEAD_OBJECT) {
                release()
            }
        } catch (_: Exception) {
        }
    }

    /**
     * Writes native-endian PCM16 stereo bytes directly from a JNI DirectByteBuffer without array copies.
     */
    @Synchronized
    fun pushPcmDirect(pcmBytes: ByteBuffer) {
        val len = pcmBytes.remaining()
        if (muted || len <= 0) return
        val t = ensureTrack() ?: return
        try {
            val written = t.write(pcmBytes, len, AudioTrack.WRITE_NON_BLOCKING)
            if (written == AudioTrack.ERROR_DEAD_OBJECT) {
                release()
            }
        } catch (_: Exception) {
        }
    }

    @Synchronized
    fun setVolume(v: Float) {
        volume = v.coerceIn(0f, 1.5f)
        runCatching { track?.setVolume(if (muted) 0f else volume.coerceIn(0f, 1.0f)) }
    }

    @Synchronized
    fun setMuted(m: Boolean) {
        muted = m
        runCatching { track?.setVolume(if (m) 0f else volume.coerceIn(0f, 1.0f)) }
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
