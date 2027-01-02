package com.lanremote.app.host

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.view.Display
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import java.nio.ByteBuffer
import com.lanremote.app.util.LowLatencyWifiLock
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Process
import android.util.DisplayMetrics
import android.util.Log
import android.view.Surface
import com.lanremote.app.R
import android.view.WindowManager
import androidx.core.content.ContextCompat
import androidx.core.content.IntentCompat
import com.lanremote.app.MainActivity
import com.lanremote.app.bridge.NativeBridge
import com.lanremote.app.ui.i18n.stringsFor
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Android 15–17 compliant MediaProjection foreground service hosting zero-copy
 * VirtualDisplay -> MediaCodec hardware encoding (H.264 / H.265) and optional audio capture.
 */
class ScreenCaptureService : Service() {
    private val mainHandler = Handler(Looper.getMainLooper())
    private var mediaProjection: MediaProjection? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var encoder: MediaCodec? = null
    private var inputSurface: Surface? = null
    private var encodeThread: Thread? = null
    private val encoding = AtomicBoolean(false)
    private val stopping = AtomicBoolean(false)
    @Volatile
    private var privacyActive = false

    private var audioRecord: AudioRecord? = null
    private var audioThread: Thread? = null
    private val capturingAudio = AtomicBoolean(false)
    private var lowLatencyWifiLock: LowLatencyWifiLock? = null

    private var currentWidth = 1080
    private var currentHeight = 1920
    private var currentFps = 60
    private var currentBitrateKbps = 12_000
    private var currentIsHevc = false
    private var requestedWidth = 1080
    private var requestedHeight = 1920
    private var requestedFps = 60
    private var requestedIsHevc = false
    private var currentDensityDpi = DisplayMetrics.DENSITY_HIGH

    private data class EncoderParams(
        val width: Int,
        val height: Int,
        val fps: Int,
        val bitrateBps: Int,
        val profile: Int?,
        val level: Int?,
    )

    private val projectionCallback = object : MediaProjection.Callback() {
        override fun onStop() {
            Log.i(TAG, "MediaProjection stopped by system")
            stopAll()
            NativeBridge.nativeStopHost()
            stopSelf()
        }

        override fun onCapturedContentResize(width: Int, height: Int) {
            Log.i(TAG, "Captured content resized: ${width}x${height}")
            if (!encoding.get() || stopping.get() || width < 320 || height < 240) {
                return
            }
            val (cw, ch) = clampAspectPreserving(width, height)
            val dm = getSystemService(Context.DISPLAY_SERVICE) as DisplayManager
            val refreshHz = (dm.getDisplay(Display.DEFAULT_DISPLAY)?.refreshRate ?: 60f)
                .toInt()
                .coerceIn(30, 240)
            NativeBridge.nativeUpdateDisplayMetrics(width, height, refreshHz, currentDensityDpi)
            Thread({
                if (encoding.get() && !stopping.get()) {
                    startOrReconfigure(cw, ch, requestedFps, currentBitrateKbps, requestedIsHevc)
                }
            }, "lanremote-resize").start()
        }
    }

    private fun alignDown(value: Int, align: Int, minVal: Int): Int {
        val a = align.coerceAtLeast(2)
        val minAligned = ((minVal + a - 1) / a) * a
        return ((value / a) * a).coerceAtLeast(minAligned)
    }

    private fun clampAspectPreserving(width: Int, height: Int): Pair<Int, Int> {
        var w = width.coerceAtLeast(1).toDouble()
        var h = height.coerceAtLeast(1).toDouble()
        val maxW = if (h > w) 2160.0 else 3840.0
        val maxH = if (h > w) 3840.0 else 2160.0
        if (w > maxW || h > maxH) {
            val scale = minOf(maxW / w, maxH / h)
            w = kotlin.math.round(w * scale)
            h = kotlin.math.round(h * scale)
        }
        val cw = (w.toInt().coerceIn(320, maxW.toInt())) and 1.inv()
        val ch = (h.toInt().coerceIn(240, maxH.toInt())) and 1.inv()
        return cw.coerceAtLeast(320) to ch.coerceAtLeast(240)
    }

    private fun resolveEncoderParams(
        mc: MediaCodec,
        mime: String,
        reqW: Int,
        reqH: Int,
        reqFps: Int,
        reqBitrateKbps: Int,
        isHevc: Boolean,
        force16Align: Boolean = false,
    ): EncoderParams {
        val caps = runCatching { mc.codecInfo.getCapabilitiesForType(mime) }.getOrNull()
        val vc = caps?.videoCapabilities
        val wAlign = if (force16Align) {
            maxOf(16, vc?.widthAlignment ?: 16)
        } else {
            (vc?.widthAlignment ?: 2).coerceAtLeast(2)
        }
        val hAlign = if (force16Align) {
            maxOf(16, vc?.heightAlignment ?: 16)
        } else {
            (vc?.heightAlignment ?: 2).coerceAtLeast(2)
        }

        val (baseW, baseH) = clampAspectPreserving(reqW, reqH)
        var w = alignDown(baseW, wAlign, 320)
        var h = alignDown(baseH, hAlign, 240)
        var fps = reqFps.coerceIn(15, 120)
        var bitrateBps = reqBitrateKbps.coerceIn(500, 80_000) * 1000

        if (vc != null) {
            val maxW = vc.supportedWidths.upper
            val maxH = vc.supportedHeights.upper
            val minW = vc.supportedWidths.lower
            val minH = vc.supportedHeights.lower
            if (w > maxW || h > maxH) {
                val scale = minOf(maxW.toDouble() / w.toDouble(), maxH.toDouble() / h.toDouble())
                w = alignDown(kotlin.math.round(w * scale).toInt(), wAlign, minW.coerceAtLeast(320))
                h = alignDown(kotlin.math.round(h * scale).toInt(), hAlign, minH.coerceAtLeast(240))
            }
            if (!vc.isSizeSupported(w, h)) {
                val a16W = alignDown(w, maxOf(16, vc.widthAlignment), minW.coerceAtLeast(320))
                val a16H = alignDown(h, maxOf(16, vc.heightAlignment), minH.coerceAtLeast(240))
                if (vc.isSizeSupported(a16W, a16H)) {
                    w = a16W
                    h = a16H
                } else {
                    val origW = w
                    val origH = h
                    for (scale in listOf(0.85, 0.75, 0.6, 0.5)) {
                        val cw = alignDown(kotlin.math.round(origW * scale).toInt(), maxOf(16, vc.widthAlignment), minW)
                        val ch = alignDown(kotlin.math.round(origH * scale).toInt(), maxOf(16, vc.heightAlignment), minH)
                        if (vc.isSizeSupported(cw, ch)) {
                            w = cw
                            h = ch
                            break
                        }
                    }
                }
            }
            val maxFps = runCatching { vc.getSupportedFrameRatesFor(w, h).upper.toInt() }.getOrNull()
            if (maxFps != null && maxFps > 0) {
                fps = reqFps.coerceIn(15, maxFps.coerceAtLeast(15))
            }
            bitrateBps = (reqBitrateKbps.toLong() * 1000L)
                .coerceIn(vc.bitrateRange.lower.toLong(), vc.bitrateRange.upper.toLong())
                .toInt()
        }

        val profilePair = caps?.profileLevels?.let { levels ->
            val wanted = if (isHevc) {
                listOf(MediaCodecInfo.CodecProfileLevel.HEVCProfileMain)
            } else {
                listOf(
                    MediaCodecInfo.CodecProfileLevel.AVCProfileHigh,
                    MediaCodecInfo.CodecProfileLevel.AVCProfileMain,
                )
            }
            var best: Pair<Int, Int>? = null
            for (prof in wanted) {
                val maxLevel = levels.filter { it.profile == prof }.maxOfOrNull { it.level }
                if (maxLevel != null) {
                    best = prof to maxLevel
                    break
                }
            }
            best
        }

        return EncoderParams(
            width = w,
            height = h,
            fps = fps,
            bitrateBps = bitrateBps,
            profile = profilePair?.first,
            level = profilePair?.second,
        )
    }

    private fun selectEncoderCandidates(mime: String, width: Int, height: Int): List<String?> {
        val ranked = mutableListOf<Pair<Int, String>>()
        runCatching {
            val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
            for (info in list.codecInfos) {
                if (!info.isEncoder) continue
                if (info.supportedTypes.none { it.equals(mime, ignoreCase = true) }) continue
                val isHw = info.isHardwareAccelerated && !info.isSoftwareOnly
                if (!isHw) continue
                val caps = runCatching { info.getCapabilitiesForType(mime) }.getOrNull() ?: continue
                val sizeOk = runCatching { caps.videoCapabilities?.isSizeSupported(width, height) == true }
                    .getOrDefault(false)
                val lowLatency = runCatching {
                    caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
                }.getOrDefault(false)
                val score = when {
                    lowLatency && sizeOk -> 40
                    sizeOk -> 30
                    lowLatency -> 20
                    else -> 10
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

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        instance = this
        lowLatencyWifiLock = LowLatencyWifiLock(this, "lanremote_host_ll")
        ensureNotificationChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopAll()
            NativeBridge.nativeStopHost()
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }
        if (intent?.action == ACTION_DISABLE_PRIVACY) {
            Thread({ NativeBridge.nativeDisableHostPrivacy() }, "lanremote-priv-off").start()
            return START_NOT_STICKY
        }

        // Android 15+: MUST call startForeground with FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
        // before calling getMediaProjection(). Catch SecurityException cleanly if PROJECT_MEDIA
        // is denied/revoked (e.g., on multi-user/automotive profiles).
        try {
            startForeground(
                NOTIFICATION_ID,
                buildNotification(),
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION,
            )
        } catch (e: SecurityException) {
            Log.e(TAG, "Cannot start mediaProjection FGS: ${e.message}")
            NativeBridge.onEventJson(
                """{"type":"host_error","message":"系统未授予屏幕共享前台服务权限 (PROJECT_MEDIA)，请在系统设置中允许后重试"}""",
            )
            stopSelf()
            return START_NOT_STICKY
        }

        val resultCode = intent?.getIntExtra(EXTRA_RESULT_CODE, 0) ?: 0
        val data = intent?.let { IntentCompat.getParcelableExtra(it, EXTRA_RESULT_DATA, Intent::class.java) }
        if (mediaProjection == null) {
            if (data == null || resultCode == 0) {
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
                return START_NOT_STICKY
            }
            val mgr = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
            val proj = try {
                mgr.getMediaProjection(resultCode, data)
            } catch (e: Exception) {
                Log.e(TAG, "getMediaProjection failed: ${e.message}")
                null
            }
            if (proj == null) {
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
                return START_NOT_STICKY
            }
            proj.registerCallback(projectionCallback, mainHandler)
            mediaProjection = proj
            stopping.set(false)

            val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager
            val bounds = wm.currentWindowMetrics.bounds
            currentDensityDpi = resources.configuration.densityDpi.coerceAtLeast(160)
            currentWidth = bounds.width().coerceAtLeast(320) and 1.inv()
            currentHeight = bounds.height().coerceAtLeast(240) and 1.inv()
            val dm = getSystemService(Context.DISPLAY_SERVICE) as DisplayManager
            val refreshHz = (dm.getDisplay(Display.DEFAULT_DISPLAY)?.refreshRate ?: 60f)
                .toInt()
                .coerceIn(30, 240)
            NativeBridge.ensureInitialized(applicationContext)
            NativeBridge.nativeUpdateDisplayMetrics(
                currentWidth,
                currentHeight,
                refreshHz,
                currentDensityDpi,
            )
            NativeBridge.nativeSetPermissions(
                screenCapture = true,
                accessibility = RemoteControlAccessibilityService.isRunning(),
            )
            Thread({
                if (stopping.get()) return@Thread
                val ok = NativeBridge.nativeStartHost()
                if (!ok || stopping.get()) {
                    NativeBridge.nativeStopHost()
                    mainHandler.post {
                        stopAll()
                        stopForeground(STOP_FOREGROUND_REMOVE)
                        stopSelf()
                    }
                }
            }, "lanremote-host-start").start()
        }
        return START_NOT_STICKY
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        Log.w(TAG, "Foreground service timeout (fgsType=$fgsType), stopping capture cleanly")
        stopAll()
        NativeBridge.nativeStopHost()
        stopSelf()
    }

    @Synchronized
    fun startOrReconfigure(
        width: Int,
        height: Int,
        fps: Int,
        bitrateKbps: Int,
        isHevc: Boolean,
        allowDownscaleFallback: Boolean = true,
    ) {
        val proj = mediaProjection ?: return
        val (w, h) = clampAspectPreserving(width, height)
        val f = fps.coerceIn(15, 120)
        val br = bitrateKbps.coerceIn(500, 80_000)

        // Update bitrate in place to avoid tearing down MediaCodec or flashing an IDR glitch,
        // matching against requested parameters so encoder-clamped dimensions don't trigger restarts.
        val activeEnc = encoder
        if (encoding.get() && activeEnc != null &&
            w == requestedWidth && h == requestedHeight && f == requestedFps && isHevc == requestedIsHevc
        ) {
            if (br != currentBitrateKbps) {
                currentBitrateKbps = br
                runCatching {
                    activeEnc.setParameters(Bundle().apply {
                        putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, br.coerceIn(500, 80_000) * 1000)
                    })
                }
            }
            return
        }

        stopEncoderOnly()
        requestedWidth = w
        requestedHeight = h
        requestedFps = f
        requestedIsHevc = isHevc

        val mime = if (isHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        var mc: MediaCodec? = null
        var surf: Surface? = null
        var opened = false
        var actualW = w
        var actualH = h
        var actualFps = f
        var actualBrKbps = br
        var lastError: String? = null
        val tierNames = listOf("hw-ull+profile", "hw-ll+profile-compat", "hw-ll-noprofile", "minimal-omx")
        val candidates = selectEncoderCandidates(mime, w, h)
        outer@ for (candidateName in candidates) {
            for (tier in tierNames.indices) {
                var candidate: MediaCodec? = null
                try {
                    candidate = if (candidateName != null) {
                        MediaCodec.createByCodecName(candidateName)
                    } else {
                        MediaCodec.createEncoderByType(mime)
                    }
                    val caps = runCatching { candidate.codecInfo.getCapabilitiesForType(mime) }.getOrNull()
                    val supportsVbr = runCatching {
                        caps?.encoderCapabilities?.isBitrateModeSupported(
                            MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR,
                        ) == true
                    }.getOrDefault(false)
                    val supportsLowLatency = runCatching {
                        caps?.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency) == true
                    }.getOrDefault(false)
                    val params = resolveEncoderParams(
                        candidate,
                        mime,
                        w,
                        h,
                        f,
                        br,
                        isHevc,
                        force16Align = (tier == 3),
                    )
                    val bitrateMode = if (supportsVbr) {
                        MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR
                    } else {
                        MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR
                    }
                    val format = MediaFormat.createVideoFormat(mime, params.width, params.height).apply {
                        setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                        setInteger(MediaFormat.KEY_BIT_RATE, params.bitrateBps)
                        setInteger(MediaFormat.KEY_FRAME_RATE, params.fps)
                        when (tier) {
                            0 -> {
                                setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
                                setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
                                setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
                                setInteger(MediaFormat.KEY_BITRATE_MODE, bitrateMode)
                                setInteger(MediaFormat.KEY_OPERATING_RATE, params.fps)
                                setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                                setInteger(MediaFormat.KEY_LATENCY, 1)
                                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 4)
                                setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 100_000L)
                                if (supportsLowLatency) {
                                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                                }
                                setInteger(MediaFormat.KEY_PRIORITY, 0)
                                setInteger(MediaFormat.KEY_PREPEND_HEADER_TO_SYNC_FRAMES, 1)
                                if (params.profile != null) {
                                    setInteger(MediaFormat.KEY_PROFILE, params.profile)
                                    if (params.level != null) {
                                        setInteger(MediaFormat.KEY_LEVEL, params.level)
                                    }
                                }
                            }
                            1 -> {
                                setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
                                setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
                                setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
                                setInteger(MediaFormat.KEY_BITRATE_MODE, bitrateMode)
                                setInteger(MediaFormat.KEY_OPERATING_RATE, params.fps)
                                setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 4)
                                setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 100_000L)
                                setInteger(MediaFormat.KEY_PRIORITY, 0)
                                if (params.profile != null) {
                                    setInteger(MediaFormat.KEY_PROFILE, params.profile)
                                }
                            }
                            2 -> {
                                setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
                                setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
                                setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
                                setInteger(MediaFormat.KEY_BITRATE_MODE, bitrateMode)
                                setInteger(MediaFormat.KEY_OPERATING_RATE, params.fps)
                                setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
                                setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 100_000L)
                                setInteger(MediaFormat.KEY_PRIORITY, 0)
                            }
                            else -> {
                                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
                            }
                        }
                    }
                    candidate.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                    surf = candidate.createInputSurface()
                    candidate.start()
                    val vd = virtualDisplay
                    if (vd == null) {
                        virtualDisplay = proj.createVirtualDisplay(
                            "LANRemote-Host",
                            params.width,
                            params.height,
                            currentDensityDpi,
                            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                            surf,
                            null,
                            mainHandler,
                        )
                    } else {
                        vd.resize(params.width, params.height, currentDensityDpi)
                        vd.surface = surf
                    }
                    mc = candidate
                    actualW = params.width
                    actualH = params.height
                    actualFps = params.fps
                    actualBrKbps = (params.bitrateBps / 1000).coerceAtLeast(1)
                    opened = true
                    Log.i(TAG, "Configured ${candidate.name} using tier=${tierNames[tier]} (${params.width}x${params.height}@${params.fps}fps ${actualBrKbps}kbps)")
                    break@outer
                } catch (e: Exception) {
                    lastError = e.message ?: e.javaClass.simpleName
                    Log.w(TAG, "Encoder ${candidateName ?: "default"} tier=${tierNames[tier]} failed ($mime ${w}x${h}@${f}fps): $lastError")
                    runCatching { candidate?.stop() }
                    runCatching { candidate?.release() }
                    runCatching { surf?.release() }
                    surf = null
                }
            }
        }
        if (!opened || mc == null || surf == null) {
            if (isHevc) {
                startOrReconfigure(w, h, f, br, false, allowDownscaleFallback)
                return
            }
            if (allowDownscaleFallback && (w > 1280 || h > 1280 || f > 30)) {
                val scale = minOf(1.0, 1280.0 / maxOf(w, h).toDouble())
                val fw = alignDown(kotlin.math.round(w * scale).toInt(), 16, 320)
                val fh = alignDown(kotlin.math.round(h * scale).toInt(), 16, 240)
                val ff = minOf(f, 30)
                Log.w(TAG, "Retrying H.264 encoder at downscaled fallback ${fw}x${fh}@${ff}fps")
                startOrReconfigure(fw, fh, ff, minOf(br, 8_000), false, allowDownscaleFallback = false)
                return
            }
            val safeErr = (lastError ?: "unknown").replace("\\", "\\\\").replace("\"", "\\\"")
            Log.e(TAG, "All encoder fallbacks failed ($mime ${w}x${h}@${f}fps): $safeErr")
            NativeBridge.onEventJson(
                """{"type":"host_error","message":"视频编码器启动失败 ($mime ${w}x${h}@${f}fps): $safeErr"}""",
            )
            return
        }

        currentWidth = actualW
        currentHeight = actualH
        currentFps = actualFps
        currentBitrateKbps = actualBrKbps
        currentIsHevc = isHevc
        encoder = mc
        inputSurface = surf
        encoding.set(true)
        lowLatencyWifiLock?.acquire()
        encodeThread = Thread({ drainEncoderLoop(mc, actualW, actualH, isHevc) }, "lanremote-enc").apply {
            priority = Thread.MAX_PRIORITY
            start()
        }
        Log.i(TAG, "Started host encoder ${mc.name} ($mime ${actualW}x${actualH}@${actualFps}fps ${actualBrKbps}kbps)")
    }

    @Synchronized
    fun requestKeyframe() {
        try {
            val params = Bundle().apply {
                putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
            }
            encoder?.setParameters(params)
        } catch (_: Exception) {
        }
    }

    @Synchronized
    fun setCodec(isHevc: Boolean) {
        if (currentIsHevc != isHevc) {
            startOrReconfigure(requestedWidth, requestedHeight, requestedFps, currentBitrateKbps, isHevc)
        }
    }

    private fun drainEncoderLoop(mc: MediaCodec, width: Int, height: Int, isHevc: Boolean) {
        runCatching { Process.setThreadPriority(Process.THREAD_PRIORITY_DISPLAY) }
        val info = MediaCodec.BufferInfo()
        var csdBytes: ByteArray? = null
        while (encoding.get()) {
            val outIdx = try {
                mc.dequeueOutputBuffer(info, 10_000L)
            } catch (_: Exception) {
                break
            }
            if (outIdx < 0) continue
            val buf = try {
                mc.getOutputBuffer(outIdx)
            } catch (_: Exception) {
                break
            }
            if (buf != null && info.size > 0) {
                val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                if (isConfig) {
                    val packet = ByteArray(info.size)
                    buf.position(info.offset)
                    buf.limit(info.offset + info.size)
                    buf.get(packet)
                    csdBytes = packet
                } else {
                    val flagKey = (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0
                    val isKey = flagKey || containsKeyframeNal(buf, info.offset, info.size, isHevc)
                    val csd = csdBytes
                    val prependCsd = if (isKey && csd != null &&
                        !containsParameterSet(buf, info.offset, info.size, isHevc)
                    ) {
                        csd
                    } else {
                        null
                    }
                    if (buf.isDirect) {
                        NativeBridge.nativeOnEncodedVideoBuffer(
                            buf,
                            info.offset,
                            info.size,
                            prependCsd,
                            width,
                            height,
                            info.presentationTimeUs,
                            isKey,
                            isHevc,
                        )
                    } else {
                        val packet = ByteArray(info.size)
                        buf.position(info.offset)
                        buf.limit(info.offset + info.size)
                        buf.get(packet)
                        val out = if (prependCsd != null) {
                            ByteArray(prependCsd.size + packet.size).also {
                                System.arraycopy(prependCsd, 0, it, 0, prependCsd.size)
                                System.arraycopy(packet, 0, it, prependCsd.size, packet.size)
                            }
                        } else {
                            packet
                        }
                        NativeBridge.nativeOnEncodedVideoPacket(
                            out,
                            width,
                            height,
                            info.presentationTimeUs,
                            isKey,
                            isHevc,
                        )
                    }
                }
            }
            try {
                mc.releaseOutputBuffer(outIdx, false)
            } catch (_: Exception) {
                break
            }
        }
    }

    private fun containsKeyframeNal(buf: ByteBuffer, offset: Int, size: Int, isHevc: Boolean): Boolean {
        val limit = (offset + size).coerceAtMost(buf.capacity())
        var i = offset
        while (i + 4 < limit) {
            if (buf.get(i) == 0.toByte() && buf.get(i + 1) == 0.toByte()) {
                val sc = when {
                    buf.get(i + 2) == 1.toByte() -> 3
                    i + 5 < limit && buf.get(i + 2) == 0.toByte() && buf.get(i + 3) == 1.toByte() -> 4
                    else -> 0
                }
                if (sc > 0) {
                    val nal = buf.get(i + sc).toInt() and 0xFF
                    if (isHevc) {
                        val ntype = (nal shr 1) and 0x3F
                        if (ntype in 16..21) return true
                        if (ntype in 0..15) return false
                    } else {
                        val ntype = nal and 0x1F
                        if (ntype == 5) return true
                        if (ntype in 1..4) return false
                    }
                    i += sc + 1
                    continue
                }
            }
            i++
        }
        return false
    }

    private fun containsParameterSet(buf: ByteBuffer, offset: Int, size: Int, isHevc: Boolean): Boolean {
        val limit = (offset + size).coerceAtMost(buf.capacity())
        var i = offset
        while (i + 4 < limit) {
            if (buf.get(i) == 0.toByte() && buf.get(i + 1) == 0.toByte()) {
                val sc = when {
                    buf.get(i + 2) == 1.toByte() -> 3
                    i + 5 < limit && buf.get(i + 2) == 0.toByte() && buf.get(i + 3) == 1.toByte() -> 4
                    else -> 0
                }
                if (sc > 0) {
                    val nal = buf.get(i + sc).toInt() and 0xFF
                    if (isHevc) {
                        val ntype = (nal shr 1) and 0x3F
                        if (ntype == 33) return true
                        if (ntype in 0..21) return false
                    } else {
                        val ntype = nal and 0x1F
                        if (ntype == 7) return true
                        if (ntype in 1..5) return false
                    }
                    i += sc + 1
                    continue
                }
            }
            i++
        }
        return false
    }

    @Synchronized
    fun startAudioCapture() {
        if (capturingAudio.get()) return
        val proj = mediaProjection ?: return
        if (ContextCompat.checkSelfPermission(this, android.Manifest.permission.RECORD_AUDIO)
            != PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        val sampleRate = 48_000
        val config = AudioPlaybackCaptureConfiguration.Builder(proj)
            .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
            .addMatchingUsage(AudioAttributes.USAGE_GAME)
            .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
            .build()
        val format = AudioFormat.Builder()
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setSampleRate(sampleRate)
            .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
            .build()
        val minBuf = AudioRecord.getMinBufferSize(
            sampleRate,
            AudioFormat.CHANNEL_IN_STEREO,
            AudioFormat.ENCODING_PCM_16BIT,
        ).coerceAtLeast(960 * 2)

        val rec = try {
            AudioRecord.Builder()
                .setAudioPlaybackCaptureConfig(config)
                .setAudioFormat(format)
                .setBufferSizeInBytes(minBuf)
                .build()
        } catch (e: Exception) {
            Log.w(TAG, "AudioPlaybackCapture unavailable: ${e.message}")
            return
        }

        if (rec.state != AudioRecord.STATE_INITIALIZED) {
            Log.w(TAG, "AudioRecord failed to initialize")
            runCatching { rec.release() }
            return
        }

        audioRecord = rec
        capturingAudio.set(true)
        rec.startRecording()
        audioThread = Thread({
            runCatching { Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO) }
            // 5ms chunks @ 48kHz stereo = 240 frames * 2 channels = 480 samples
            val chunk = ShortArray(480)
            while (capturingAudio.get()) {
                val read = rec.read(chunk, 0, chunk.size)
                if (read < 0) {
                    Log.w(TAG, "AudioRecord read error: $read")
                    break
                }
                if (read > 0) {
                    val payload = if (read == chunk.size) chunk else chunk.copyOf(read)
                    NativeBridge.nativeOnCapturedAudioPcm(payload)
                }
            }
        }, "lanremote-audio-cap").apply { start() }
    }

    @Synchronized
    fun stopAudioCapture() {
        capturingAudio.set(false)
        // Stop before join so a blocking AudioRecord.read() returns immediately.
        val rec = audioRecord
        audioRecord = null
        rec?.let { runCatching { it.stop() } }
        audioThread?.join(500)
        audioThread = null
        rec?.let { runCatching { it.release() } }
    }

    @Synchronized
    fun stopCaptureOnly() {
        stopEncoderOnly()
        stopAudioCapture()
    }

    private fun stopEncoderOnly() {
        encoding.set(false)
        lowLatencyWifiLock?.release()
        encodeThread?.join(300)
        encodeThread = null
        encoder?.let {
            try {
                it.stop()
            } catch (_: Exception) {
            }
            try {
                it.release()
            } catch (_: Exception) {
            }
        }
        encoder = null
        try {
            virtualDisplay?.surface = null
        } catch (_: Exception) {
        }
        inputSurface?.release()
        inputSurface = null
    }

    fun setPrivacyActive(active: Boolean) {
        if (privacyActive == active) return
        privacyActive = active
        refreshNotification()
    }

    fun refreshNotification() {
        mainHandler.post {
            if (stopping.get() || mediaProjection == null) return@post
            val mgr = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            mgr.notify(NOTIFICATION_ID, buildNotification())
        }
    }

    @Synchronized
    private fun stopAll() {
        stopping.set(true)
        privacyActive = false
        stopCaptureOnly()
        lowLatencyWifiLock?.release()
        virtualDisplay?.release()
        virtualDisplay = null
        mediaProjection?.let {
            try {
                it.unregisterCallback(projectionCallback)
            } catch (_: Exception) {
            }
            try {
                it.stop()
            } catch (_: Exception) {
            }
        }
        mediaProjection = null
        NativeBridge.nativeSetPermissions(
            screenCapture = false,
            accessibility = RemoteControlAccessibilityService.isRunning(),
        )
    }

    override fun onDestroy() {
        val hadHost = mediaProjection != null
        stopAll()
        if (hadHost) {
            NativeBridge.nativeStopHost()
        }
        if (instance === this) {
            instance = null
        }
        super.onDestroy()
    }

    private fun ensureNotificationChannel() {
        val mgr = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val channel = NotificationChannel(
            CHANNEL_ID,
            "LANRemote 屏幕共享",
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "局域网远程被控屏幕共享与音频捕获通知"
        }
        mgr.createNotificationChannel(channel)
    }

    private fun buildNotification(): Notification {
        val s = stringsFor(NativeBridge.uiLanguage)
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val stopIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, ScreenCaptureService::class.java).apply { action = ACTION_STOP },
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val builder = Notification.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_lanremote)
            .setContentIntent(openIntent)
            .setOngoing(true)
        if (privacyActive) {
            val disablePrivacyIntent = PendingIntent.getService(
                this,
                2,
                Intent(this, ScreenCaptureService::class.java).apply { action = ACTION_DISABLE_PRIVACY },
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            builder
                .setContentTitle(s.notifPrivacyTitle)
                .setContentText(s.notifPrivacyText)
                .addAction(
                    Notification.Action.Builder(
                        null,
                        s.disablePrivacy,
                        disablePrivacyIntent,
                    ).build(),
                )
        } else {
            builder
                .setContentTitle(s.notifHostTitle)
                .setContentText(s.notifHostText)
        }
        return builder
            .addAction(
                Notification.Action.Builder(
                    null,
                    s.notifStopSharing,
                    stopIntent,
                ).build(),
            )
            .build()
    }

    companion object {
        private const val TAG = "LANRemoteHostSvc"
        private const val CHANNEL_ID = "lanremote_host_capture"
        private const val NOTIFICATION_ID = 1001
        const val ACTION_STOP = "com.lanremote.app.action.STOP_HOST"
        const val ACTION_DISABLE_PRIVACY = "com.lanremote.app.action.DISABLE_PRIVACY"
        const val EXTRA_RESULT_CODE = "result_code"
        const val EXTRA_RESULT_DATA = "result_data"

        @Volatile
        var instance: ScreenCaptureService? = null
            private set

        fun start(context: Context, resultCode: Int, data: Intent) {
            val intent = Intent(context, ScreenCaptureService::class.java).apply {
                putExtra(EXTRA_RESULT_CODE, resultCode)
                putExtra(EXTRA_RESULT_DATA, data)
            }
            ContextCompat.startForegroundService(context, intent)
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, ScreenCaptureService::class.java))
        }
    }
}
