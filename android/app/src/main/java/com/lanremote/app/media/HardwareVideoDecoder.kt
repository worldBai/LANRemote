package com.lanremote.app.media

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Process
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * Zero-copy low-latency H.264 / H.265 hardware decoder rendering directly to a `SurfaceView` `Surface`.
 */
class HardwareVideoDecoder {
    private val lock = ReentrantLock()
    private var surface: Surface? = null
    private var codec: MediaCodec? = null
    private var currentIsHevc: Boolean = false
    @Volatile
    private var currentWidth: Int = 0
    @Volatile
    private var currentHeight: Int = 0
    private var configured: Boolean = false
    private val codecGen = AtomicInteger(0)
    @Volatile
    private var drainRunning = false
    private var drainThread: Thread? = null
    private var cachedSps: ByteArray? = null
    private var cachedPps: ByteArray? = null
    private var cachedVps: ByteArray? = null
    private var cachedParamsIsHevc: Boolean = false
    private var cachedParamsWidth: Int = 0
    private var cachedParamsHeight: Int = 0
    private var pendingKeyframe: ByteArray? = null
    private var pendingWidth: Int = 0
    private var pendingHeight: Int = 0
    private var pendingPtsUs: Long = 0L
    private var pendingIsHevc: Boolean = false
    private val loggedFirstRender = AtomicBoolean(false)
    @Volatile
    private var waitingForKeyframe: Boolean = true
    private val drainBroken = AtomicBoolean(false)
    private val lastRenderTimeNs = AtomicLong(0L)
    private val inputsSinceRender = AtomicInteger(0)
    private var configuredMaxInputSize: Int = 0

    fun attachSurface(newSurface: Surface?) {
        lock.withLock {
            if (surface === newSurface) return
            releaseCodecLocked()
            surface = newSurface
            if (newSurface != null && newSurface.isValid) {
                val kf = pendingKeyframe
                if (kf != null) {
                    val w = pendingWidth
                    val h = pendingHeight
                    val pts = pendingPtsUs
                    val hevc = pendingIsHevc
                    pendingKeyframe = null
                    val paramsMismatch = cachedParamsIsHevc != hevc ||
                        (w > 0 && cachedParamsWidth > 0 && w != cachedParamsWidth) ||
                        (h > 0 && cachedParamsHeight > 0 && h != cachedParamsHeight)
                    if (paramsMismatch) {
                        cachedVps = null
                        cachedSps = null
                        cachedPps = null
                    }
                    extractParameterSets(kf, hevc)
                    cachedParamsIsHevc = hevc
                    if (w > 0) cachedParamsWidth = w
                    if (h > 0) cachedParamsHeight = h
                    submitAnnexBLocked(kf, w, h, pts, hevc)
                } else {
                    waitingForKeyframe = true
                }
            }
        }
    }

    fun release() {
        lock.withLock {
            releaseCodecLocked()
            surface = null
            cachedSps = null
            cachedPps = null
            cachedVps = null
            cachedParamsIsHevc = false
            cachedParamsWidth = 0
            cachedParamsHeight = 0
            pendingKeyframe = null
            pendingWidth = 0
            pendingHeight = 0
            pendingPtsUs = 0L
            pendingIsHevc = false
            loggedFirstRender.set(false)
            configuredMaxInputSize = 0
        }
    }

    fun submitAnnexB(data: ByteArray, width: Int, height: Int, ptsUs: Long, isHevc: Boolean): Boolean {
        if (data.isEmpty()) return true
        val isKf = containsKeyframe(data, isHevc)
        lock.withLock {
            val streamChanged = cachedParamsIsHevc != isHevc ||
                (width > 0 && cachedParamsWidth > 0 && width != cachedParamsWidth) ||
                (height > 0 && cachedParamsHeight > 0 && height != cachedParamsHeight)
            if (streamChanged) {
                cachedVps = null
                cachedSps = null
                cachedPps = null
            }
            extractParameterSets(data, isHevc)
            cachedParamsIsHevc = isHevc
            if (width > 0) cachedParamsWidth = width
            if (height > 0) cachedParamsHeight = height
            val targetSurface = surface
            if (targetSurface == null || !targetSurface.isValid) {
                if (isKf) {
                    pendingKeyframe = data.copyOf()
                    pendingWidth = width
                    pendingHeight = height
                    pendingPtsUs = ptsUs
                    pendingIsHevc = isHevc
                }
                return true
            }
            return submitAnnexBLocked(data, width, height, ptsUs, isHevc)
        }
    }

    private fun submitAnnexBLocked(data: ByteArray, width: Int, height: Int, ptsUs: Long, isHevc: Boolean): Boolean {
        val targetSurface = surface ?: return true
        if (!targetSurface.isValid) return true

        val isKf = containsKeyframe(data, isHevc)
        if (drainBroken.getAndSet(false)) {
            Log.w(TAG, "Decoder output thread exited unexpectedly, resetting")
            releaseCodecLocked()
        }
        if (configured && !isKf && inputsSinceRender.get() >= 15) {
            val lastR = lastRenderTimeNs.get()
            if (lastR > 0L && (System.nanoTime() - lastR) > 1_000_000_000L) {
                Log.w(TAG, "Decoder output stalled >1s after ${inputsSinceRender.get()} inputs, resetting")
                releaseCodecLocked()
                return false
            }
        }

        val needReconfig = !configured ||
            currentIsHevc != isHevc ||
            (width > 0 && width != currentWidth) ||
            (height > 0 && height != currentHeight) ||
            (configuredMaxInputSize > 0 && data.size > configuredMaxInputSize)

        if (waitingForKeyframe && !isKf) {
            return false
        }

        if (needReconfig) {
            if (!isKf) {
                waitingForKeyframe = true
                return false
            }
            val w = if (width > 0) width else currentWidth.coerceAtLeast(1280)
            val h = if (height > 0) height else currentHeight.coerceAtLeast(720)
            if (!configureLocked(w, h, isHevc, data.size)) {
                waitingForKeyframe = true
                return false
            }
        }

        val mc = codec ?: return false
        try {
            val inIdx = mc.dequeueInputBuffer(25_000L)
            if (inIdx < 0) {
                Log.w(TAG, "dequeueInputBuffer timed out (isKf=$isKf, size=${data.size}); requesting keyframe")
                waitingForKeyframe = true
                return false
            }
            val buf = mc.getInputBuffer(inIdx)
            if (buf != null && buf.capacity() >= data.size) {
                buf.clear()
                buf.put(data)
                val flags = if (isKf) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                mc.queueInputBuffer(inIdx, 0, data.size, ptsUs, flags)
                if (isKf) {
                    waitingForKeyframe = false
                    inputsSinceRender.set(1)
                    lastRenderTimeNs.set(System.nanoTime())
                } else {
                    inputsSinceRender.incrementAndGet()
                }
                return true
            } else {
                Log.w(TAG, "Input buffer too small (cap=${buf?.capacity()}, need=${data.size}); reconfiguring and requesting keyframe")
                val nextCap = maxOf(configuredMaxInputSize, data.size * 2)
                releaseCodecLocked()
                configuredMaxInputSize = nextCap
                return false
            }
        } catch (e: Exception) {
            Log.w(TAG, "MediaCodec decode error, resetting: ${e.message}")
            releaseCodecLocked()
            return false
        }
    }

    private fun startDrainThreadLocked(mc: MediaCodec, gen: Int) {
        drainRunning = true
        val t = Thread({
            runCatching { Process.setThreadPriority(Process.THREAD_PRIORITY_DISPLAY) }
            val info = MediaCodec.BufferInfo()
            val peekInfo = MediaCodec.BufferInfo()
            while (drainRunning && codecGen.get() == gen) {
                val outIdx = try {
                    mc.dequeueOutputBuffer(info, 10_000L)
                } catch (_: IllegalStateException) {
                    if (drainRunning && codecGen.get() == gen) {
                        drainBroken.set(true)
                    }
                    break
                } catch (e: Exception) {
                    if (drainRunning && codecGen.get() == gen) {
                        Log.w(TAG, "Decoder output loop failed: ${e.message}")
                        drainBroken.set(true)
                    }
                    break
                }
                if (outIdx >= 0) {
                    // Drain any extra queued outputs non-blockingly and render only the newest frame.
                    var latestIdx = outIdx
                    while (drainRunning && codecGen.get() == gen) {
                        val nextIdx = try {
                            mc.dequeueOutputBuffer(peekInfo, 0L)
                        } catch (_: Exception) {
                            break
                        }
                        if (nextIdx >= 0) {
                            runCatching { mc.releaseOutputBuffer(latestIdx, false) }
                            latestIdx = nextIdx
                        } else if (nextIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                            runCatching { Log.i(TAG, "Decoder output format changed: ${mc.outputFormat}") }
                        } else {
                            break
                        }
                    }
                    runCatching {
                        mc.releaseOutputBuffer(latestIdx, true)
                        lastRenderTimeNs.set(System.nanoTime())
                        inputsSinceRender.set(0)
                    }
                    if (loggedFirstRender.compareAndSet(false, true)) {
                        Log.i(TAG, "First video frame rendered on Surface (${currentWidth}x${currentHeight})")
                    }
                } else if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    runCatching { Log.i(TAG, "Decoder output format changed: ${mc.outputFormat}") }
                }
            }
        }, "lanremote-dec-out").apply {
            isDaemon = true
            priority = Thread.MAX_PRIORITY
            start()
        }
        drainThread = t
    }

    private fun buildMediaFormat(
        mime: String,
        width: Int,
        height: Int,
        isHevc: Boolean,
        tier: Int,
        maxInputSize: Int,
    ): MediaFormat = MediaFormat.createVideoFormat(mime, width, height).apply {
        when (tier) {
            0 -> {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                setInteger(MediaFormat.KEY_OPERATING_RATE, 120)
            }
            1 -> {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                setInteger(MediaFormat.KEY_PRIORITY, 0)
            }
        }
        setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxInputSize)
        if (isHevc) {
            val vps = cachedVps
            val sps = cachedSps
            val pps = cachedPps
            if (vps != null && sps != null && pps != null) {
                val csd0 = ByteArray(vps.size + sps.size + pps.size)
                System.arraycopy(vps, 0, csd0, 0, vps.size)
                System.arraycopy(sps, 0, csd0, vps.size, sps.size)
                System.arraycopy(pps, 0, csd0, vps.size + sps.size, pps.size)
                setByteBuffer("csd-0", ByteBuffer.wrap(csd0))
            }
        } else {
            cachedSps?.let { setByteBuffer("csd-0", ByteBuffer.wrap(it)) }
            cachedPps?.let { setByteBuffer("csd-1", ByteBuffer.wrap(it)) }
        }
    }

    private fun configureLocked(width: Int, height: Int, isHevc: Boolean, minInputSize: Int = 0): Boolean {
        val targetSurface = surface ?: return false
        if (!targetSurface.isValid) return false
        releaseCodecLocked()

        val mime = if (isHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val maxInput = maxOf(width * height, 1_048_576, minInputSize)
        val tierNames = listOf("low-latency+120fps", "low-latency", "standard fallback")
        for (tier in tierNames.indices) {
            val format = buildMediaFormat(mime, width, height, isHevc, tier, maxInput)
            var mc: MediaCodec? = null
            try {
                mc = MediaCodec.createDecoderByType(mime)
                mc.configure(format, targetSurface, null, 0)
                mc.start()
                codec = mc
                currentWidth = width
                currentHeight = height
                currentIsHevc = isHevc
                configured = true
                configuredMaxInputSize = maxInput
                loggedFirstRender.set(false)
                val gen = codecGen.incrementAndGet()
                startDrainThreadLocked(mc, gen)
                Log.i(TAG, "Started ${mc.name} ($mime ${width}x${height}, ${tierNames[tier]})")
                return true
            } catch (e: Exception) {
                try {
                    mc?.release()
                } catch (_: Exception) {
                }
                if (tier < tierNames.lastIndex) {
                    Log.w(TAG, "${tierNames[tier]} configure failed ($mime ${width}x${height}): ${e.message}; retrying ${tierNames[tier + 1]}")
                } else {
                    Log.e(TAG, "Failed to start MediaCodec decoder ($mime ${width}x${height}): ${e.message}")
                }
            }
        }
        releaseCodecLocked()
        return false
    }

    private fun releaseCodecLocked() {
        configured = false
        waitingForKeyframe = true
        drainBroken.set(false)
        inputsSinceRender.set(0)
        lastRenderTimeNs.set(0L)
        drainRunning = false
        codecGen.incrementAndGet()
        val dt = drainThread
        drainThread = null
        // Drain thread never acquires `lock`, so joining here cannot deadlock.
        if (dt != null && dt !== Thread.currentThread()) {
            dt.interrupt()
            runCatching { dt.join(300L) }
        }
        val mc = codec ?: return
        codec = null
        try {
            mc.stop()
        } catch (_: Exception) {
        }
        try {
            mc.release()
        } catch (_: Exception) {
        }
    }

    private fun extractParameterSets(data: ByteArray, isHevc: Boolean) {
        var i = 0
        while (i + 3 < data.size) {
            val scLen = startCodeLen(data, i)
            if (scLen == 0) {
                i++
                continue
            }
            val nalStart = i + scLen
            var next = nalStart
            while (next + 3 < data.size && startCodeLen(data, next) == 0) {
                next++
            }
            val nalEnd = if (next + 3 >= data.size) data.size else next
            if (nalStart < nalEnd) {
                if (isHevc) {
                    val nalType = (data[nalStart].toInt() shr 1) and 0x3F
                    when (nalType) {
                        32 -> cachedVps = data.copyOfRange(i, nalEnd)
                        33 -> cachedSps = data.copyOfRange(i, nalEnd)
                        34 -> cachedPps = data.copyOfRange(i, nalEnd)
                    }
                } else {
                    val nalType = data[nalStart].toInt() and 0x1F
                    when (nalType) {
                        7 -> cachedSps = data.copyOfRange(i, nalEnd)
                        8 -> cachedPps = data.copyOfRange(i, nalEnd)
                    }
                }
            }
            i = nalEnd
        }
    }

    private fun containsKeyframe(data: ByteArray, isHevc: Boolean): Boolean {
        var i = 0
        while (i + 3 < data.size) {
            val scLen = startCodeLen(data, i)
            if (scLen == 0) {
                i++
                continue
            }
            val nalStart = i + scLen
            if (nalStart < data.size) {
                if (isHevc) {
                    val nalType = (data[nalStart].toInt() shr 1) and 0x3F
                    if (nalType == 19 || nalType == 20 || nalType == 21) return true
                } else {
                    val nalType = data[nalStart].toInt() and 0x1F
                    if (nalType == 5) return true
                }
            }
            i = nalStart + 1
        }
        return false
    }

    private fun startCodeLen(data: ByteArray, idx: Int): Int {
        if (idx + 3 < data.size && data[idx] == 0.toByte() && data[idx + 1] == 0.toByte()) {
            if (data[idx + 2] == 1.toByte()) return 3
            if (idx + 4 < data.size && data[idx + 2] == 0.toByte() && data[idx + 3] == 1.toByte()) return 4
        }
        return 0
    }

    companion object {
        private const val TAG = "LANRemoteDecoder"
    }
}
