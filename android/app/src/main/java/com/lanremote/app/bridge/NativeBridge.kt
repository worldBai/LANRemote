package com.lanremote.app.bridge

import android.content.Context
import android.os.Build
import android.os.Environment
import com.lanremote.app.host.RemoteControlAccessibilityService
import com.lanremote.app.host.ScreenCaptureService
import com.lanremote.app.media.HardwareVideoDecoder
import com.lanremote.app.media.LowLatencyAudioPlayer
import com.lanremote.app.ui.i18n.UiLang
import com.lanremote.app.util.ClipboardBridge
import java.nio.ByteBuffer

/**
 * Singleton JNI gateway between Kotlin Android services/UI and Rust `liblanremote_android.so`.
 */
object NativeBridge {
    @Volatile
    private var loaded = false

    @Volatile
    var eventListener: ((String) -> Unit)? = null

    @Volatile
    var openAccessibilitySettingsHandler: (() -> Unit)? = null

    @Volatile
    var hostCaptureController: HostCaptureController? = null

    @Volatile
    var privacySilentMode: Boolean = false

    @Volatile
    var uiLanguage: UiLang = UiLang.ZH_HANS

    val videoDecoder = HardwareVideoDecoder()
    val audioPlayer = LowLatencyAudioPlayer()
    var clipboardBridge: ClipboardBridge? = null

    interface HostCaptureController {
        fun startCapture(width: Int, height: Int, fps: Int, bitrateKbps: Int, isHevc: Boolean)
        fun reconfigure(width: Int, height: Int, fps: Int, bitrateKbps: Int, isHevc: Boolean)
        fun requestKeyframe()
        fun setCodec(isHevc: Boolean)
        fun stopCapture()
        fun startAudio()
        fun stopAudio()
    }

    @Synchronized
    fun ensureInitialized(context: Context): Boolean {
        if (!loaded) {
            System.loadLibrary("lanremote_android")
            loaded = true
        }
        val appCtx = context.applicationContext
        if (clipboardBridge == null) {
            clipboardBridge = ClipboardBridge(appCtx) {
                nativeOnClipboardChanged()
            }
        }
        val downloadDir = appCtx.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS)
            ?: appCtx.filesDir.resolve("downloads")
        val model = "${Build.MANUFACTURER} ${Build.MODEL}".trim().ifEmpty { "Android" }
        val ok = nativeInit(
            this,
            appCtx.filesDir.absolutePath,
            downloadDir.absolutePath,
            model,
        )
        if (ok) {
            runCatching {
                val cfg = org.json.JSONObject(nativeGetConfigJson())
                val mode = if (cfg.isNull("privacy_display_mode")) "Hint" else cfg.optString("privacy_display_mode", "Hint")
                privacySilentMode = (mode == "FullBlack")
                val langWire = if (cfg.isNull("language")) "ZhHans" else cfg.optString("language", "ZhHans")
                uiLanguage = UiLang.fromWire(langWire)
            }
        }
        return ok
    }

    // ---- Callbacks invoked from Rust worker threads (must match JNI signatures exactly) ----

    fun onEventJson(json: String) {
        eventListener?.invoke(json)
    }

    fun onVideoPacket(data: ByteArray, width: Int, height: Int, ptsUs: Long, isHevc: Boolean): Boolean {
        return videoDecoder.submitAnnexB(data, width, height, ptsUs, isHevc)
    }

    fun onVideoPacketDirect(data: ByteBuffer, width: Int, height: Int, ptsUs: Long, isHevc: Boolean): Boolean {
        return videoDecoder.submitAnnexBDirect(data, width, height, ptsUs, isHevc)
    }

    fun onAudioPcm(pcm: ShortArray) {
        audioPlayer.pushPcm(pcm)
    }

    fun onAudioPcmDirect(pcmBytes: ByteBuffer) {
        audioPlayer.pushPcmDirect(pcmBytes)
    }

    fun onAudioVolume(volume: Float) {
        audioPlayer.setVolume(volume)
    }

    fun onAudioMuted(muted: Boolean) {
        audioPlayer.setMuted(muted)
    }

    fun onStartHostCapture(width: Int, height: Int, fps: Int, bitrateKbps: Int, isHevc: Boolean) {
        hostCaptureController?.startCapture(width, height, fps, bitrateKbps, isHevc)
            ?: ScreenCaptureService.instance?.startOrReconfigure(width, height, fps, bitrateKbps, isHevc)
    }

    fun onReconfigureHostCapture(width: Int, height: Int, fps: Int, bitrateKbps: Int, isHevc: Boolean) {
        hostCaptureController?.reconfigure(width, height, fps, bitrateKbps, isHevc)
            ?: ScreenCaptureService.instance?.startOrReconfigure(width, height, fps, bitrateKbps, isHevc)
    }

    fun onRequestHostKeyframe() {
        hostCaptureController?.requestKeyframe()
            ?: ScreenCaptureService.instance?.requestKeyframe()
    }

    fun onSetHostCodec(isHevc: Boolean) {
        hostCaptureController?.setCodec(isHevc)
            ?: ScreenCaptureService.instance?.setCodec(isHevc)
    }

    fun onStopHostCapture() {
        hostCaptureController?.stopCapture()
            ?: ScreenCaptureService.instance?.stopCaptureOnly()
    }

    fun onStartHostAudio() {
        hostCaptureController?.startAudio()
            ?: ScreenCaptureService.instance?.startAudioCapture()
    }

    fun onStopHostAudio() {
        hostCaptureController?.stopAudio()
            ?: ScreenCaptureService.instance?.stopAudioCapture()
    }

    fun onRemoteInput(
        kind: Int,
        normX: Float,
        normY: Float,
        button: Int,
        pressed: Boolean,
        dx: Float,
        dy: Float,
        logicalKey: String,
        vkCode: Int,
        mods: Int,
    ) {
        RemoteControlAccessibilityService.instance?.handleRemoteInput(
            kind, normX, normY, button, pressed, dx, dy, logicalKey, vkCode, mods,
        )
    }

    fun onSetPrivacyCurtain(enabled: Boolean, blockLocalInput: Boolean): Boolean {
        val svc = RemoteControlAccessibilityService.instance
        if (svc == null) {
            if (!enabled) {
                ScreenCaptureService.instance?.setPrivacyActive(false)
            }
            return false
        }
        val ok = svc.setPrivacyCurtain(enabled, blockLocalInput)
        if (!enabled) {
            ScreenCaptureService.instance?.setPrivacyActive(false)
        } else if (ok) {
            ScreenCaptureService.instance?.setPrivacyActive(true)
        }
        return ok
    }

    fun onReleaseRemoteInput() {
        RemoteControlAccessibilityService.instance?.releaseAllRemoteInput()
    }

    fun onOpenAccessibilitySettings() {
        openAccessibilitySettingsHandler?.invoke()
    }

    fun onReadClipboard(): String? {
        return clipboardBridge?.readText()
    }

    fun onWriteClipboard(text: String) {
        clipboardBridge?.writeText(text)
    }

    // ---- Native functions implemented in Rust ----

    external fun nativeInit(
        bridge: NativeBridge,
        filesDir: String,
        downloadDir: String,
        deviceName: String,
    ): Boolean

    external fun nativeGetConfigJson(): String
    external fun nativeSaveConfigJson(configJson: String): Boolean
    external fun nativeSetUnattendedPassword(password: String): Boolean
    external fun nativeClearUnattendedPassword(): Boolean
    external fun nativeGetSavedPassword(endpoint: String, fingerprint: String): String

    external fun nativeStartDiscovery(): Boolean
    external fun nativeGetDiscoveredJson(): String
    external fun nativeWakePeer(macAddr: String, endpoint: String): Boolean
    external fun nativeSetSavedPeerMac(endpoint: String, macAddr: String): Boolean

    external fun nativeUpdateDisplayMetrics(width: Int, height: Int, refreshHz: Int, densityDpi: Int)
    external fun nativeSetPermissions(screenCapture: Boolean, accessibility: Boolean)

    external fun nativeStartHost(): Boolean
    external fun nativeStopHost()
    external fun nativeGetHostStatusJson(): String
    external fun nativeDisconnectHostClient()
    external fun nativeDisableHostPrivacy()
    external fun nativeRefreshPin(): String
    external fun nativeRespondApproval(id: String, approve: Boolean)

    external fun nativeOnEncodedVideoPacket(
        data: ByteArray,
        width: Int,
        height: Int,
        ptsUs: Long,
        isKeyframe: Boolean,
        isHevc: Boolean,
    )

    external fun nativeOnEncodedVideoBuffer(
        buf: ByteBuffer,
        offset: Int,
        size: Int,
        csd: ByteArray?,
        width: Int,
        height: Int,
        ptsUs: Long,
        isKeyframe: Boolean,
        isHevc: Boolean,
    )

    external fun nativeRequestKeyframe()

    external fun nativeOnCapturedAudioPcm(pcm: ShortArray)
    external fun nativeOnClipboardChanged()

    external fun nativeConnect(
        endpoint: String,
        fingerprint: String,
        authMode: String,
        secret: String,
        rememberPassword: Boolean,
    )

    external fun nativeCancelConnect()
    external fun nativeRemoveSavedPeer(endpoint: String): Boolean
    external fun nativeDisconnect()
    external fun nativeSendMouseMove(normX: Float, normY: Float)
    external fun nativeSendMouseButton(normX: Float, normY: Float, button: Int, pressed: Boolean)
    external fun nativeSendMouseWheel(dx: Float, dy: Float)
    external fun nativeSendMouseRelative(dx: Float, dy: Float)
    external fun nativeSendMouseButtonRelative(button: Int, pressed: Boolean)
    external fun nativeSendKey(logicalKey: String, vkCode: Int, pressed: Boolean, mods: Int)
    external fun nativeSetResolution(mode: String, width: Int, height: Int, applyHostMode: Boolean)
    external fun nativeSetCodec(isHevc: Boolean)
    external fun nativeSetFps(fps: Int)
    external fun nativeSetBitrate(bitrateKbps: Int)
    external fun nativeSetAutoBitrate(enabled: Boolean)
    external fun nativeSetShowCursor(show: Boolean)
    external fun nativeSetAudioEnabled(enabled: Boolean)
    external fun nativeSetAudioVolume(volume: Float)
    external fun nativeSetPrivacy(enabled: Boolean, blockLocalInput: Boolean)
    external fun nativeSendFiles(paths: Array<String>)
    external fun nativeAcceptFileOffer(transferId: String)
    external fun nativeUpdateGamepad(
        index: Int,
        buttons: Int,
        lt: Int,
        rt: Int,
        lx: Int,
        ly: Int,
        rx: Int,
        ry: Int,
    )
    external fun nativeClearGamepads()

    external fun nativeGetTelemetryJson(): String
}
