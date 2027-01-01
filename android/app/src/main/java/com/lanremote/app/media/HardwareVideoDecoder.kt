package com.lanremote.app.media

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Process
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

data class DecoderStats(
    val decoderName: String,
    val decodeMs: Float,
    val droppedFrames: Long,
)

/**
 * Zero-copy low-latency H.264 / H.265 hardware decoder rendering directly to a `SurfaceView` `Surface`.
 */
class HardwareVideoDecoder {
    private val lock = ReentrantLock()
    private val timingLock = Any()
    private val ptsRing = LongArray(TIMING_RING_SIZE)
    private val enqueueNsRing = LongArray(TIMING_RING_SIZE)
    private var ptsRingCursor = 0
    private var surface: Surface? = null
    private var codec: MediaCodec? = null
    @Volatile
    private var activeDecoderName: String = ""
    private val decodeUsEma = AtomicInteger(0)
    private val droppedOutputFrames = AtomicLong(0L)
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
                    extractParameterSets(ByteBuffer.wrap(kf), hevc)
                    cachedParamsIsHevc = hevc
                    if (w > 0) cachedParamsWidth = w
                    if (h > 0) cachedParamsHeight = h
                    val buf = ByteBuffer.wrap(kf)
                    val isKf = inspectAnnexBHeader(buf, hevc)
                    submitAnnexBLocked(buf, w, h, pts, hevc, isKf)
                } else {
                    waitingForKeyframe = true
                }
            }
        }
    }

    fun getStats(): DecoderStats = DecoderStats(
        decoderName = activeDecoderName,
        decodeMs = decodeUsEma.get() / 1000f,
        droppedFrames = droppedOutputFrames.get(),
    )

    /**
     * Resets the underlying MediaCodec instance for a silent session reconnect while keeping
     * the attached Surface alive so the last rendered frame remains visible without flicker.
     */
    fun prepareForReconnect() {
        lock.withLock {
            releaseCodecLocked()
            cachedSps = null
            cachedPps = null
            cachedVps = null
            pendingKeyframe = null
            configuredMaxInputSize = 0
            synchronized(timingLock) {
                ptsRing.fill(Long.MIN_VALUE)
                enqueueNsRing.fill(0L)
                ptsRingCursor = 0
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
            activeDecoderName = ""
            decodeUsEma.set(0)
            droppedOutputFrames.set(0L)
            synchronized(timingLock) {
                ptsRing.fill(Long.MIN_VALUE)
                enqueueNsRing.fill(0L)
                ptsRingCursor = 0
            }
        }
    }

    fun submitAnnexB(data: ByteArray, width: Int, height: Int, ptsUs: Long, isHevc: Boolean): Boolean {
        if (data.isEmpty()) return true
        return submitAnnexBDirect(ByteBuffer.wrap(data), width, height, ptsUs, isHevc)
    }

    /**
     * Submits an encoded Annex-B access unit without copying it into a JVM ByteArray.
     * Callers may reuse or free [data] immediately after this synchronous call returns.
     */
    fun submitAnnexBDirect(data: ByteBuffer, width: Int, height: Int, ptsUs: Long, isHevc: Boolean): Boolean {
        val len = data.remaining()
        if (len <= 0) return true
        val startPos = data.position()
        val endPos = data.limit()
        lock.withLock {
            val streamChanged = cachedParamsIsHevc != isHevc ||
                (width > 0 && cachedParamsWidth > 0 && width != cachedParamsWidth) ||
                (height > 0 && cachedParamsHeight > 0 && height != cachedParamsHeight)
            if (streamChanged) {
                cachedVps = null
                cachedSps = null
                cachedPps = null
            }
            val isKf = inspectAnnexBHeader(data, isHevc)
            data.position(startPos)
            data.limit(endPos)
            cachedParamsIsHevc = isHevc
            if (width > 0) cachedParamsWidth = width
            if (height > 0) cachedParamsHeight = height
            val targetSurface = surface
            if (targetSurface == null || !targetSurface.isValid) {
                if (isKf) {
                    val copy = ByteArray(len)
                    data.get(copy)
                    data.position(startPos)
                    pendingKeyframe = copy
                    pendingWidth = width
                    pendingHeight = height
                    pendingPtsUs = ptsUs
                    pendingIsHevc = isHevc
                }
                return true
            }
            return submitAnnexBLocked(data, width, height, ptsUs, isHevc, isKf)
        }
    }

    private fun submitAnnexBLocked(
        data: ByteBuffer,
        width: Int,
        height: Int,
        ptsUs: Long,
        isHevc: Boolean,
        isKf: Boolean,
    ): Boolean {
        val targetSurface = surface ?: return true
        if (!targetSurface.isValid) return true

        val startPos = data.position()
        val endPos = data.limit()
        val size = endPos - startPos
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
            (configuredMaxInputSize > 0 && size > configuredMaxInputSize)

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
            if (!configureLocked(w, h, isHevc, size)) {
                waitingForKeyframe = true
                return false
            }
        }

        val mc = codec ?: return false
        try {
            val inIdx = mc.dequeueInputBuffer(16_000L)
            if (inIdx < 0) {
                Log.w(TAG, "dequeueInputBuffer timed out (isKf=$isKf, size=$size); requesting keyframe")
                waitingForKeyframe = true
                return false
            }
            val buf = mc.getInputBuffer(inIdx)
            if (buf != null && buf.capacity() >= size) {
                buf.clear()
                data.position(startPos)
                data.limit(endPos)
                buf.put(data)
                data.position(startPos)
                val nowNs = System.nanoTime()
                recordEnqueueTime(ptsUs, nowNs)
                val flags = if (isKf) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                mc.queueInputBuffer(inIdx, 0, size, ptsUs, flags)
                if (isKf) {
                    waitingForKeyframe = false
                    inputsSinceRender.set(1)
                    lastRenderTimeNs.set(nowNs)
                } else {
                    inputsSinceRender.incrementAndGet()
                }
                return true
            } else {
                Log.w(TAG, "Input buffer too small (cap=${buf?.capacity()}, need=$size); reconfiguring and requesting keyframe")
                val nextCap = maxOf(configuredMaxInputSize, size * 2)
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

    private fun recordEnqueueTime(ptsUs: Long, nowNs: Long) {
        synchronized(timingLock) {
            val slot = ptsRingCursor and (TIMING_RING_SIZE - 1)
            ptsRing[slot] = ptsUs
            enqueueNsRing[slot] = nowNs
            ptsRingCursor = (ptsRingCursor + 1) and (TIMING_RING_SIZE - 1)
        }
    }

    private fun takeEnqueueTime(ptsUs: Long): Long {
        synchronized(timingLock) {
            for (i in 0 until TIMING_RING_SIZE) {
                if (ptsRing[i] == ptsUs) {
                    val ts = enqueueNsRing[i]
                    ptsRing[i] = Long.MIN_VALUE
                    return ts
                }
            }
            return 0L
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
                    var latestPtsUs = info.presentationTimeUs
                    var skipped = 0L
                    while (drainRunning && codecGen.get() == gen) {
                        val nextIdx = try {
                            mc.dequeueOutputBuffer(peekInfo, 0L)
                        } catch (_: Exception) {
                            break
                        }
                        if (nextIdx >= 0) {
                            runCatching { mc.releaseOutputBuffer(latestIdx, false) }
                            latestIdx = nextIdx
                            latestPtsUs = peekInfo.presentationTimeUs
                            skipped++
                        } else if (nextIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                            runCatching { Log.i(TAG, "Decoder output format changed: ${mc.outputFormat}") }
                        } else {
                            break
                        }
                    }
                    if (skipped > 0L) {
                        droppedOutputFrames.addAndGet(skipped)
                    }
                    runCatching {
                        mc.releaseOutputBuffer(latestIdx, true)
                        val nowNs = System.nanoTime()
                        lastRenderTimeNs.set(nowNs)
                        inputsSinceRender.set(0)
                        val enqNs = takeEnqueueTime(latestPtsUs)
                        if (enqNs > 0L && nowNs >= enqNs) {
                            val sampleUs = ((nowNs - enqNs) / 1000L).coerceIn(0L, 500_000L).toInt()
                            val prev = decodeUsEma.get()
                            val next = if (prev == 0) sampleUs else ((prev * 4 + sampleUs) / 5)
                            decodeUsEma.set(next)
                        }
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

    private fun selectDecoderCandidates(mime: String, width: Int, height: Int): List<String?> {
        val ranked = mutableListOf<Pair<Int, String>>()
        runCatching {
            val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
            for (info in list.codecInfos) {
                if (info.isEncoder) continue
                val supportsMime = info.supportedTypes.any { it.equals(mime, ignoreCase = true) }
                if (!supportsMime) continue
                val caps = runCatching { info.getCapabilitiesForType(mime) }.getOrNull() ?: continue
                val isHw = info.isHardwareAccelerated && !info.isSoftwareOnly
                if (!isHw) continue
                val lowLatency = runCatching {
                    caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
                }.getOrDefault(false)
                val sizeOk = runCatching { caps.videoCapabilities?.isSizeSupported(width, height) == true }
                    .getOrDefault(false)
                val nameBonus = if (info.name.contains("low_latency", ignoreCase = true)) 1 else 0
                val score = when {
                    lowLatency && sizeOk -> 40 + nameBonus
                    sizeOk -> 30 + nameBonus
                    lowLatency -> 20 + nameBonus
                    else -> 10 + nameBonus
                }
                ranked.add(score to info.name)
            }
        }
        val names = ranked
            .sortedByDescending { it.first }
            .map { it.second }
            .distinct()
            .take(2)
            .toMutableList<String?>()
        names.add(null)
        return names
    }

    private fun applyVendorLowLatencyKeys(format: MediaFormat, codecName: String) {
        val lower = codecName.lowercase()
        when {
            lower.startsWith("c2.qti.") || lower.startsWith("omx.qcom.") -> {
                format.setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
            }
            lower.startsWith("c2.mtk.") || lower.startsWith("omx.mtk.") -> {
                format.setInteger("vendor.low-latency.enable", 1)
            }
            lower.startsWith("c2.exynos.") || lower.startsWith("omx.exynos.") -> {
                format.setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
            }
            lower.startsWith("c2.hisi.") || lower.startsWith("omx.hisi.") -> {
                format.setInteger("vendor.hisi-ext-low-latency-video-dec.video-scene-for-low-latency-req", 1)
                format.setInteger("vendor.hisi-ext-low-latency-video-dec.video-scene-for-low-latency-rdy", -1)
            }
        }
    }

    private fun buildMediaFormat(
        mime: String,
        codecName: String,
        width: Int,
        height: Int,
        isHevc: Boolean,
        tier: Int,
        maxInputSize: Int,
        supportedMaxFps: Int,
    ): MediaFormat = MediaFormat.createVideoFormat(mime, width, height).apply {
        if (tier <= 2) {
            setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
            setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
            setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
        }
        when (tier) {
            0 -> {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
                applyVendorLowLatencyKeys(this, codecName)
            }
            1 -> {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                setInteger(MediaFormat.KEY_OPERATING_RATE, supportedMaxFps)
            }
            2 -> {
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
        if (width != currentWidth || height != currentHeight || isHevc != currentIsHevc) {
            configuredMaxInputSize = 0
        }
        releaseCodecLocked()

        val mime = if (isHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val maxInput = maxOf(width * height, 1_048_576, minInputSize, configuredMaxInputSize)
        val tierNames = listOf("max-oprate+vendor-ll", "max-fps+ll", "low-latency", "standard fallback")
        val candidates = selectDecoderCandidates(mime, width, height)
        for (candidateName in candidates) {
            val triedName = candidateName ?: "default"
            val supportedMaxFps = runCatching {
                val probe = if (candidateName != null) {
                    MediaCodec.createByCodecName(candidateName)
                } else {
                    MediaCodec.createDecoderByType(mime)
                }
                try {
                    val vc = probe.codecInfo.getCapabilitiesForType(mime).videoCapabilities
                    vc?.getSupportedFrameRatesFor(width, height)?.upper?.toInt()?.coerceIn(30, 240) ?: 120
                } finally {
                    runCatching { probe.release() }
                }
            }.getOrDefault(120)

            for (tier in tierNames.indices) {
                var mc: MediaCodec? = null
                try {
                    mc = if (candidateName != null) {
                        MediaCodec.createByCodecName(candidateName)
                    } else {
                        MediaCodec.createDecoderByType(mime)
                    }
                    val format = buildMediaFormat(
                        mime,
                        mc.name,
                        width,
                        height,
                        isHevc,
                        tier,
                        maxInput,
                        supportedMaxFps,
                    )
                    mc.configure(format, targetSurface, null, 0)
                    mc.start()
                    codec = mc
                    activeDecoderName = mc.name
                    currentWidth = width
                    currentHeight = height
                    currentIsHevc = isHevc
                    configured = true
                    configuredMaxInputSize = maxInput
                    loggedFirstRender.set(false)
                    val gen = codecGen.incrementAndGet()
                    startDrainThreadLocked(mc, gen)
                    Log.i(TAG, "Started ${mc.name} ($mime ${width}x${height}, ${tierNames[tier]}, maxFps=$supportedMaxFps)")
                    return true
                } catch (e: Exception) {
                    try {
                        mc?.release()
                    } catch (_: Exception) {
                    }
                    if (tier < tierNames.lastIndex) {
                        Log.w(TAG, "$triedName ${tierNames[tier]} failed ($mime ${width}x${height}): ${e.message}; retrying ${tierNames[tier + 1]}")
                    } else {
                        Log.w(TAG, "$triedName failed all tiers ($mime ${width}x${height}): ${e.message}")
                    }
                }
            }
        }
        Log.e(TAG, "Failed to start any MediaCodec decoder ($mime ${width}x${height})")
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

    /**
     * Single-pass Annex-B header inspector: caches parameter sets (VPS/SPS/PPS) and
     * returns whether the access unit is a keyframe, stopping at the first VCL slice NAL.
     */
    private fun inspectAnnexBHeader(buf: ByteBuffer, isHevc: Boolean): Boolean {
        val start = buf.position()
        val limit = buf.limit()
        var i = start
        while (i + 3 < limit) {
            val scLen = startCodeLen(buf, i, limit)
            if (scLen == 0) {
                i++
                continue
            }
            val nalStart = i + scLen
            if (nalStart >= limit) break
            val headerByte = buf.get(nalStart).toInt() and 0xFF
            if (isHevc) {
                val nalType = (headerByte shr 1) and 0x3F
                if (nalType in 16..21) return true
                if (nalType in 0..15) return false
                if (nalType == 32 || nalType == 33 || nalType == 34) {
                    val nalEnd = findNextStartCode(buf, nalStart + 1, limit)
                    val copy = copySlice(buf, i, nalEnd)
                    when (nalType) {
                        32 -> cachedVps = copy
                        33 -> cachedSps = copy
                        34 -> cachedPps = copy
                    }
                    i = nalEnd
                    continue
                }
            } else {
                val nalType = headerByte and 0x1F
                if (nalType == 5) return true
                if (nalType in 1..4) return false
                if (nalType == 7 || nalType == 8) {
                    val nalEnd = findNextStartCode(buf, nalStart + 1, limit)
                    val copy = copySlice(buf, i, nalEnd)
                    when (nalType) {
                        7 -> cachedSps = copy
                        8 -> cachedPps = copy
                    }
                    i = nalEnd
                    continue
                }
            }
            i = nalStart + 1
        }
        return false
    }

    private fun extractParameterSets(buf: ByteBuffer, isHevc: Boolean) {
        inspectAnnexBHeader(buf, isHevc)
    }

    private fun findNextStartCode(buf: ByteBuffer, from: Int, limit: Int): Int {
        var next = from
        while (next + 3 < limit && startCodeLen(buf, next, limit) == 0) {
            next++
        }
        return if (next + 3 >= limit) limit else next
    }

    private fun copySlice(buf: ByteBuffer, from: Int, to: Int): ByteArray {
        val len = (to - from).coerceAtLeast(0)
        val out = ByteArray(len)
        val oldPos = buf.position()
        val oldLim = buf.limit()
        buf.position(from)
        buf.limit(to)
        buf.get(out)
        buf.position(oldPos)
        buf.limit(oldLim)
        return out
    }

    private fun startCodeLen(buf: ByteBuffer, idx: Int, limit: Int): Int {
        if (idx + 3 < limit && buf.get(idx) == 0.toByte() && buf.get(idx + 1) == 0.toByte()) {
            if (buf.get(idx + 2) == 1.toByte()) return 3
            if (idx + 4 < limit && buf.get(idx + 2) == 0.toByte() && buf.get(idx + 3) == 1.toByte()) return 4
        }
        return 0
    }

    companion object {
        private const val TAG = "LANRemoteDecoder"
        private const val TIMING_RING_SIZE = 32
    }
}
