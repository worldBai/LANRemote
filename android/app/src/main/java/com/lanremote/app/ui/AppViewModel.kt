package com.lanremote.app.ui

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.lanremote.app.bridge.NativeBridge
import com.lanremote.app.host.ScreenCaptureService
import com.lanremote.app.ui.i18n.UiLang
import com.lanremote.app.ui.i18n.stringsFor
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.util.concurrent.atomic.AtomicLong
import org.json.JSONArray
import org.json.JSONObject

data class DiscoveredItem(
    val id: String,
    val name: String,
    val os: String,
    val endpoint: String,
    val fingerprint: String,
    val resolution: String,
    val authModes: String,
    val macAddr: String? = null,
)

data class SavedPeerItem(
    val name: String,
    val endpoint: String,
    val os: String,
    val fingerprint: String,
    val hasSavedPassword: Boolean,
    val macAddr: String? = null,
)

data class ConnectDialogState(
    val targetName: String,
    val endpoint: String,
    val fingerprint: String,
    val authMode: String = "pin",
    val pinInput: String = "",
    val passwordInput: String = "",
    val rememberPassword: Boolean = true,
    val hasSavedPassword: Boolean = false,
    val connecting: Boolean = false,
    val error: String? = null,
)

data class ApprovalDialogState(
    val id: String,
    val clientName: String,
    val clientIp: String,
)

data class FileOfferState(
    val transferId: String,
    val count: Int,
    val totalBytes: Long,
)

data class TelemetryState(
    val rttMs: Float = 0f,
    val fps: Float = 0f,
    val bitrateKbps: Int = 0,
    val targetBitrateKbps: Int = 0,
    val autoBitrate: Boolean = true,
    val decodeMs: Float = 0f,
    val width: Int = 0,
    val height: Int = 0,
    val codecName: String = "",
    val decoderName: String = "",
)

data class SessionState(
    val hostName: String = "Remote",
    val hostOs: String = "",
    val width: Int = 0,
    val height: Int = 0,
    val privacyActive: Boolean = false,
    val audioEnabled: Boolean = true,
    val remoteCursorMode: Boolean = false,
    val syncHostResolution: Boolean = true,
    val isHevc: Boolean = false,
    val trackpadMode: Boolean = true,
    val resolutionPreset: String = "host",
    val customWidth: String = "1920",
    val customHeight: String = "1080",
    val telemetry: TelemetryState = TelemetryState(),
    val pendingFileOffer: FileOfferState? = null,
    val lastTransferNotice: String? = null,
    val inputPaused: Boolean = false,
    val reconnectingAttempt: Int? = null,
    val reconnectRemainingSecs: Int = 0,
)

data class HostState(
    val running: Boolean = false,
    val port: Int = 29480,
    val ips: List<String> = emptyList(),
    val fingerprint: String = "",
    val pin: String = "",
    val connectedClient: String? = null,
    val privacyActive: Boolean = false,
    val accessibilityEnabled: Boolean = false,
    val writeSettingsGranted: Boolean = false,
    val error: String? = null,
)

data class SettingsState(
    val language: UiLang = UiLang.ZH_HANS,
    val fps: Int = 60,
    val bitrateKbps: Int = 20_000,
    val autoBitrate: Boolean = true,
    val isHevc: Boolean = false,
    val enableAudio: Boolean = true,
    val syncHostResolution: Boolean = true,
    val remoteCursorMode: Boolean = false,
    val hasUnattendedPassword: Boolean = false,
    val darkMode: Boolean = true,
    val autoPrivacyOnConnect: Boolean = false,
    val privacyDisplayMode: String = "Hint",
)

enum class AppScreen { HOME, SESSION, SETTINGS }

data class AppUiState(
    val screen: AppScreen = AppScreen.HOME,
    val manualEndpoint: String = "",
    val discovered: List<DiscoveredItem> = emptyList(),
    val savedPeers: List<SavedPeerItem> = emptyList(),
    val connectDialog: ConnectDialogState? = null,
    val approvalDialog: ApprovalDialogState? = null,
    val session: SessionState? = null,
    val host: HostState = HostState(),
    val settings: SettingsState = SettingsState(),
    val controllerWidth: Int = 1920,
    val controllerHeight: Int = 1080,
    val toastMessage: String? = null,
)

private fun JSONObject.optNonNullString(key: String, fallback: String = ""): String =
    if (isNull(key)) fallback else optString(key, fallback)

class AppViewModel : ViewModel() {
    private val _state = MutableStateFlow(AppUiState())
    val state: StateFlow<AppUiState> = _state.asStateFlow()

    val stickyModifiers = StickyModifiersController()

    private val saveMutex = Mutex()
    private val connectDialogSeq = AtomicLong(0L)
    @Volatile
    private var rawConfigJson: String = "{}"
    private var initialized = false

    fun onNativeReady(accessibilityEnabled: Boolean) {
        if (initialized) {
            _state.update { it.copy(host = it.host.copy(accessibilityEnabled = accessibilityEnabled)) }
            hydrateHostStatus()
            return
        }
        initialized = true
        NativeBridge.eventListener = { json -> handleEventJson(json) }
        NativeBridge.nativeStartDiscovery()
        applyConfigJson(NativeBridge.nativeGetConfigJson())
        _state.update { it.copy(host = it.host.copy(accessibilityEnabled = accessibilityEnabled)) }
        hydrateHostStatus()
        refreshDiscovered()

        viewModelScope.launch {
            while (true) {
                delay(500)
                if (_state.value.session != null) {
                    val tJson = NativeBridge.nativeGetTelemetryJson()
                    runCatching {
                        val o = JSONObject(tJson)
                        if (!o.has("rtt_ms")) return@runCatching
                        val decStats = NativeBridge.videoDecoder.getStats()
                        val prevTel = _state.value.session?.telemetry
                        val tel = TelemetryState(
                            rttMs = o.optDouble("rtt_ms", 0.0).toFloat(),
                            fps = o.optDouble("fps", 0.0).toFloat(),
                            bitrateKbps = o.optInt("bitrate_kbps", 0),
                            targetBitrateKbps = o.optInt("target_bitrate_kbps", 0),
                            autoBitrate = if (o.has("auto_bitrate") && !o.isNull("auto_bitrate")) {
                                o.optBoolean("auto_bitrate", _state.value.settings.autoBitrate)
                            } else {
                                _state.value.settings.autoBitrate
                            },
                            decodeMs = decStats.decodeMs.takeIf { it > 0f }
                                ?: o.optDouble("decode_ms", 0.0).toFloat(),
                            width = o.optInt("width", 0).takeIf { it > 0 } ?: (prevTel?.width ?: 0),
                            height = o.optInt("height", 0).takeIf { it > 0 } ?: (prevTel?.height ?: 0),
                            codecName = o.optNonNullString("codec_name", ""),
                            decoderName = decStats.decoderName,
                        )
                        _state.update { s ->
                            s.session?.let { sess -> s.copy(session = sess.copy(telemetry = tel)) } ?: s
                        }
                    }
                }
            }
        }
    }

    private fun hydrateHostStatus() {
        runCatching {
            val o = JSONObject(NativeBridge.nativeGetHostStatusJson())
            val running = o.optBoolean("running", false)
            val pin = o.optNonNullString("pin", _state.value.host.pin)
            if (running) {
                val ipsArr = o.optJSONArray("ips") ?: JSONArray()
                val ips = buildList {
                    for (i in 0 until ipsArr.length()) {
                        if (!ipsArr.isNull(i)) {
                            ipsArr.optString(i).takeIf { it.isNotEmpty() }?.let(::add)
                        }
                    }
                }
                val client = o.optNonNullString("connected_client").takeIf { it.isNotEmpty() }
                val privacyActive = o.optBoolean("privacy_active", false)
                _state.update {
                    it.copy(
                        host = it.host.copy(
                            running = true,
                            port = o.optInt("port", 29480),
                            ips = ips,
                            fingerprint = o.optNonNullString("fingerprint"),
                            pin = pin,
                            connectedClient = client,
                            privacyActive = privacyActive,
                        ),
                    )
                }
            } else {
                _state.update {
                    it.copy(host = it.host.copy(running = false, connectedClient = null, privacyActive = false, pin = pin))
                }
            }
        }
    }

    fun updateAccessibilityStatus(enabled: Boolean) {
        _state.update { it.copy(host = it.host.copy(accessibilityEnabled = enabled)) }
        NativeBridge.nativeSetPermissions(
            screenCapture = ScreenCaptureService.instance != null,
            accessibility = enabled,
        )
    }

    fun updateWriteSettingsStatus(granted: Boolean) {
        _state.update { it.copy(host = it.host.copy(writeSettingsGranted = granted)) }
    }

    private fun applyConfigJson(json: String) {
        rawConfigJson = json
        runCatching {
            val o = JSONObject(json)
            val savedArr = o.optJSONArray("saved_peers") ?: JSONArray()
            val savedList = buildList {
                for (i in 0 until savedArr.length()) {
                    val p = savedArr.getJSONObject(i)
                    val endpoint = p.optNonNullString("endpoint", "")
                    val mac = p.optNonNullString("mac_addr").takeIf { it.isNotBlank() }
                    add(
                        SavedPeerItem(
                            name = p.optNonNullString("name", endpoint),
                            endpoint = endpoint,
                            os = p.optNonNullString("os", "unknown"),
                            fingerprint = p.optNonNullString("fingerprint", ""),
                            hasSavedPassword = p.has("saved_password_enc") && !p.isNull("saved_password_enc"),
                            macAddr = mac,
                        ),
                    )
                }
            }
            val codecStr = o.optNonNullString("video_codec", "H264AnnexB")
            val privacyMode = o.optNonNullString("privacy_display_mode", "Hint").ifBlank { "Hint" }
            val uiLang = UiLang.fromWire(o.optNonNullString("language", "ZhHans"))
            NativeBridge.privacySilentMode = (privacyMode == "FullBlack")
            NativeBridge.uiLanguage = uiLang
            val settings = SettingsState(
                language = uiLang,
                fps = o.optInt("default_fps", 60),
                bitrateKbps = o.optInt("default_bitrate_kbps", 20_000),
                autoBitrate = if (o.has("auto_bitrate") && !o.isNull("auto_bitrate")) o.optBoolean("auto_bitrate", true) else true,
                isHevc = codecStr == "H265AnnexB",
                enableAudio = o.optBoolean("enable_audio", true),
                syncHostResolution = o.optBoolean("sync_host_resolution", true),
                remoteCursorMode = o.optBoolean("remote_cursor_mode", false),
                hasUnattendedPassword = o.has("unattended_password_hash") && !o.isNull("unattended_password_hash"),
                darkMode = if (o.has("dark_mode") && !o.isNull("dark_mode")) o.optBoolean("dark_mode", true) else true,
                autoPrivacyOnConnect = o.optBoolean("auto_privacy_on_connect", false),
                privacyDisplayMode = privacyMode,
            )
            _state.update { it.copy(settings = settings, savedPeers = savedList) }
        }
    }

    fun loadConfig() {
        viewModelScope.launch(Dispatchers.IO) {
            saveMutex.withLock {
                applyConfigJson(NativeBridge.nativeGetConfigJson())
            }
        }
    }

    private fun saveSettings(
        nativeAction: (() -> Unit)? = null,
        transform: (SettingsState) -> SettingsState,
    ) {
        val next = transform(_state.value.settings)
        _state.update { it.copy(settings = next) }
        viewModelScope.launch(Dispatchers.IO) {
            saveMutex.withLock {
                runCatching {
                    if (nativeAction != null) {
                        // `nativeSet*` already persists `AppConfig` once; avoid a second atomic write + fsync.
                        nativeAction()
                        rawConfigJson = NativeBridge.nativeGetConfigJson().ifBlank { rawConfigJson }
                    } else {
                        val latest = _state.value.settings
                        val freshJson = NativeBridge.nativeGetConfigJson().ifBlank { rawConfigJson }
                        val o = JSONObject(freshJson)
                        o.put("language", latest.language.wireValue)
                        o.put("default_fps", latest.fps)
                        o.put("default_bitrate_kbps", latest.bitrateKbps)
                        o.put("auto_bitrate", latest.autoBitrate)
                        o.put("video_codec", if (latest.isHevc) "H265AnnexB" else "H264AnnexB")
                        o.put("enable_audio", latest.enableAudio)
                        o.put("sync_host_resolution", latest.syncHostResolution)
                        o.put("remote_cursor_mode", latest.remoteCursorMode)
                        o.put("dark_mode", latest.darkMode)
                        o.put("auto_privacy_on_connect", latest.autoPrivacyOnConnect)
                        o.put("privacy_display_mode", latest.privacyDisplayMode)
                        val serialized = o.toString()
                        rawConfigJson = serialized
                        NativeBridge.nativeSaveConfigJson(serialized)
                    }
                }
            }
        }
    }

    fun setLanguage(lang: UiLang) {
        NativeBridge.uiLanguage = lang
        com.lanremote.app.host.ScreenCaptureService.instance?.refreshNotification()
        saveSettings { it.copy(language = lang) }
    }

    fun setAutoPrivacyOnConnect(enabled: Boolean) =
        saveSettings { it.copy(autoPrivacyOnConnect = enabled) }

    fun setPrivacyDisplayMode(mode: String) {
        NativeBridge.privacySilentMode = (mode == "FullBlack")
        saveSettings { it.copy(privacyDisplayMode = mode) }
    }

    fun disableHostPrivacy() {
        viewModelScope.launch(Dispatchers.IO) {
            NativeBridge.nativeDisableHostPrivacy()
        }
    }

    fun setFps(fps: Int) {
        saveSettings(nativeAction = { NativeBridge.nativeSetFps(fps) }) { it.copy(fps = fps) }
    }

    fun setBitrate(kbps: Int) {
        saveSettings(nativeAction = { NativeBridge.nativeSetBitrate(kbps) }) { it.copy(bitrateKbps = kbps) }
    }

    fun setAutoBitrate(enabled: Boolean) {
        _state.update { s ->
            s.session?.let { sess ->
                s.copy(session = sess.copy(telemetry = sess.telemetry.copy(autoBitrate = enabled)))
            } ?: s
        }
        saveSettings(nativeAction = { NativeBridge.nativeSetAutoBitrate(enabled) }) {
            it.copy(autoBitrate = enabled)
        }
    }

    fun setCodec(isHevc: Boolean) {
        _state.update { s -> s.session?.let { s.copy(session = it.copy(isHevc = isHevc)) } ?: s }
        saveSettings(nativeAction = { NativeBridge.nativeSetCodec(isHevc) }) {
            it.copy(isHevc = isHevc)
        }
    }

    fun setAudioEnabled(enabled: Boolean) {
        _state.update { s -> s.session?.let { s.copy(session = it.copy(audioEnabled = enabled)) } ?: s }
        saveSettings(nativeAction = { NativeBridge.nativeSetAudioEnabled(enabled) }) {
            it.copy(enableAudio = enabled)
        }
    }

    fun setRemoteCursor(show: Boolean) {
        _state.update { s -> s.session?.let { s.copy(session = it.copy(remoteCursorMode = show)) } ?: s }
        saveSettings(nativeAction = { NativeBridge.nativeSetShowCursor(show) }) {
            it.copy(remoteCursorMode = show)
        }
    }

    fun setSyncHostResolution(sync: Boolean) {
        saveSettings { it.copy(syncHostResolution = sync) }
        _state.update { s -> s.session?.let { s.copy(session = it.copy(syncHostResolution = sync)) } ?: s }
        _state.value.session?.let { sess ->
            if (sess.resolutionPreset == "custom") {
                applyCustomResolution()
            } else {
                applyResolutionPreset(sess.resolutionPreset)
            }
        }
    }

    fun setUnattendedPassword(pwd: String) {
        viewModelScope.launch(Dispatchers.IO) {
            saveMutex.withLock {
                if (NativeBridge.nativeSetUnattendedPassword(pwd)) {
                    rawConfigJson = NativeBridge.nativeGetConfigJson()
                    _state.update { it.copy(settings = it.settings.copy(hasUnattendedPassword = true)) }
                }
            }
        }
    }

    fun clearUnattendedPassword() {
        viewModelScope.launch(Dispatchers.IO) {
            saveMutex.withLock {
                if (NativeBridge.nativeClearUnattendedPassword()) {
                    rawConfigJson = NativeBridge.nativeGetConfigJson()
                    _state.update { it.copy(settings = it.settings.copy(hasUnattendedPassword = false)) }
                }
            }
        }
    }

    fun navigateTo(screen: AppScreen) {
        _state.update { it.copy(screen = screen) }
    }

    fun setManualEndpoint(ep: String) {
        _state.update { it.copy(manualEndpoint = ep) }
    }

    fun openConnectDialog(name: String, endpoint: String, fingerprint: String) {
        val reqSeq = connectDialogSeq.incrementAndGet()
        val target = name.ifEmpty { endpoint }
        val preHasSaved = _state.value.savedPeers.any { sp ->
            sp.hasSavedPassword && (
                sp.endpoint == endpoint ||
                    (fingerprint.isNotEmpty() && sp.fingerprint == fingerprint)
                )
        }
        _state.update {
            it.copy(
                connectDialog = ConnectDialogState(
                    targetName = target,
                    endpoint = endpoint,
                    fingerprint = fingerprint,
                    authMode = if (preHasSaved) "password" else "pin",
                    hasSavedPassword = preHasSaved,
                ),
            )
        }
        viewModelScope.launch(Dispatchers.IO) {
            val savedPwd = NativeBridge.nativeGetSavedPassword(endpoint, fingerprint)
            if (connectDialogSeq.get() != reqSeq || savedPwd.isEmpty()) return@launch
            _state.update { s ->
                val dlg = s.connectDialog ?: return@update s
                if (dlg.endpoint != endpoint || dlg.connecting || dlg.passwordInput.isNotEmpty()) {
                    s
                } else {
                    s.copy(
                        connectDialog = dlg.copy(
                            authMode = "password",
                            passwordInput = savedPwd,
                            hasSavedPassword = true,
                        ),
                    )
                }
            }
        }
    }

    fun dismissConnectDialog() {
        connectDialogSeq.incrementAndGet()
        _state.update { it.copy(connectDialog = null) }
    }

    fun cancelConnect() {
        connectDialogSeq.incrementAndGet()
        NativeBridge.nativeCancelConnect()
        _state.update { it.copy(connectDialog = null) }
    }

    fun removeSavedPeer(endpoint: String) {
        viewModelScope.launch(Dispatchers.IO) {
            saveMutex.withLock {
                NativeBridge.nativeRemoveSavedPeer(endpoint)
                applyConfigJson(NativeBridge.nativeGetConfigJson())
            }
        }
    }

    fun wakeSavedPeer(peer: SavedPeerItem) {
        val mac = peer.macAddr?.trim().orEmpty()
        val s = stringsFor(_state.value.settings.language)
        if (mac.isEmpty()) {
            _state.update { it.copy(toastMessage = s.invalidMac) }
            return
        }
        viewModelScope.launch {
            val ok = withContext(Dispatchers.IO) {
                NativeBridge.nativeWakePeer(mac, peer.endpoint)
            }
            _state.update { it.copy(toastMessage = if (ok) s.wolSent else s.invalidMac) }
        }
    }

    fun setSavedPeerMac(endpoint: String, mac: String, onResult: (Boolean) -> Unit = {}) {
        val trimmed = mac.trim()
        viewModelScope.launch {
            val ok = withContext(Dispatchers.IO) {
                saveMutex.withLock {
                    val saved = NativeBridge.nativeSetSavedPeerMac(endpoint, trimmed)
                    if (saved) {
                        applyConfigJson(NativeBridge.nativeGetConfigJson())
                    }
                    saved
                }
            }
            onResult(ok)
        }
    }

    fun updateConnectDialog(transform: (ConnectDialogState) -> ConnectDialogState) {
        _state.update { s -> s.copy(connectDialog = s.connectDialog?.let(transform)) }
    }

    fun submitConnect() {
        val dlg = _state.value.connectDialog ?: return
        val secret = if (dlg.authMode == "password") dlg.passwordInput else dlg.pinInput
        if (secret.isBlank()) {
            updateConnectDialog { it.copy(error = "请输入认证信息") }
            return
        }
        updateConnectDialog { it.copy(connecting = true, error = null) }
        NativeBridge.nativeConnect(
            endpoint = dlg.endpoint.trim(),
            fingerprint = dlg.fingerprint,
            authMode = dlg.authMode,
            secret = secret,
            rememberPassword = dlg.rememberPassword,
        )
    }

    fun setSessionInputPaused(paused: Boolean) {
        if (paused) {
            stickyModifiers.releaseAllModifiers()
        }
        _state.update { s ->
            s.session?.let { s.copy(session = it.copy(inputPaused = paused)) } ?: s
        }
    }

    fun disconnectSession() {
        stickyModifiers.releaseAllModifiers()
        NativeBridge.nativeDisconnect()
        NativeBridge.videoDecoder.release()
        NativeBridge.audioPlayer.release()
        _state.update { it.copy(session = null, screen = AppScreen.HOME) }
    }

    fun toggleTrackpadMode() {
        _state.update { s ->
            s.session?.let { s.copy(session = it.copy(trackpadMode = !it.trackpadMode)) } ?: s
        }
    }

    fun togglePrivacy() {
        val sess = _state.value.session ?: return
        val next = !sess.privacyActive
        NativeBridge.nativeSetPrivacy(next, true)
    }

    fun updateControllerDisplaySize(width: Int, height: Int) {
        if (width >= 320 && height >= 240) {
            _state.update { it.copy(controllerWidth = width, controllerHeight = height) }
        }
    }

    fun updateCustomResolution(width: String, height: String) {
        val w = width.filter { it.isDigit() }.take(4)
        val h = height.filter { it.isDigit() }.take(4)
        _state.update { s ->
            s.session?.let { s.copy(session = it.copy(customWidth = w, customHeight = h)) } ?: s
        }
    }

    // Clamp resolution proportionally into the encoder-safe 4K ceiling (landscape or portrait) with even dimensions.
    private fun clampAspectPreservingResolution(width: Int, height: Int): Pair<Int, Int> {
        val rawW = width.coerceAtLeast(1)
        val rawH = height.coerceAtLeast(1)
        val maxW = if (rawH > rawW) 2160 else 3840
        val maxH = if (rawH > rawW) 3840 else 2160
        var w = rawW.toDouble()
        var h = rawH.toDouble()
        if (w > maxW.toDouble() || h > maxH.toDouble()) {
            val scale = minOf(maxW.toDouble() / w, maxH.toDouble() / h)
            w = kotlin.math.round(w * scale)
            h = kotlin.math.round(h * scale)
        }
        val cw = (w.toInt().coerceIn(320, maxW)) and 1.inv()
        val ch = (h.toInt().coerceIn(240, maxH)) and 1.inv()
        return cw.coerceAtLeast(320) to ch.coerceAtLeast(240)
    }

    fun applyResolutionPreset(preset: String) {
        val sync = _state.value.session?.syncHostResolution ?: _state.value.settings.syncHostResolution
        _state.update { s -> s.session?.let { s.copy(session = it.copy(resolutionPreset = preset)) } ?: s }
        when (preset) {
            "host" -> NativeBridge.nativeSetResolution("native", 0, 0, false)
            "client" -> {
                val (w, h) = clampAspectPreservingResolution(
                    _state.value.controllerWidth,
                    _state.value.controllerHeight,
                )
                NativeBridge.nativeSetResolution("custom", w, h, sync)
            }
            "720p" -> NativeBridge.nativeSetResolution("custom", 1280, 720, sync)
            "1080p" -> NativeBridge.nativeSetResolution("custom", 1920, 1080, sync)
            "1440p" -> NativeBridge.nativeSetResolution("custom", 2560, 1440, sync)
            "4k" -> NativeBridge.nativeSetResolution("custom", 3840, 2160, sync)
            "custom" -> Unit
        }
    }

    fun applyCustomResolution() {
        val sess = _state.value.session ?: return
        val w = sess.customWidth.toIntOrNull() ?: return
        val h = sess.customHeight.toIntOrNull() ?: return
        if (w <= 0 || h <= 0) return
        val (cw, ch) = clampAspectPreservingResolution(w, h)
        NativeBridge.nativeSetResolution("custom", cw, ch, sess.syncHostResolution)
    }

    fun acceptFileOffer(transferId: String) {
        NativeBridge.nativeAcceptFileOffer(transferId)
        _state.update { s -> s.session?.let { s.copy(session = it.copy(pendingFileOffer = null)) } ?: s }
    }

    fun dismissFileOffer() {
        _state.update { s -> s.session?.let { s.copy(session = it.copy(pendingFileOffer = null)) } ?: s }
    }

    fun refreshPin() {
        val pin = NativeBridge.nativeRefreshPin()
        if (pin.isNotEmpty()) {
            _state.update { it.copy(host = it.host.copy(pin = pin)) }
        }
    }

    fun respondApproval(approve: Boolean) {
        val dlg = _state.value.approvalDialog ?: return
        NativeBridge.nativeRespondApproval(dlg.id, approve)
        _state.update { it.copy(approvalDialog = null) }
    }

    fun clearToast() {
        _state.update { it.copy(toastMessage = null) }
    }

    fun refreshDiscovered() {
        viewModelScope.launch(Dispatchers.IO) {
            val json = NativeBridge.nativeGetDiscoveredJson()
            parseDiscoveredArray(json)
        }
    }

    private fun parseDiscoveredArray(json: String) {
        runCatching {
            val arr = JSONArray(json)
            val list = buildList {
                for (i in 0 until arr.length()) {
                    val d = arr.getJSONObject(i)
                    val mac = d.optNonNullString("mac_addr").takeIf { it.isNotBlank() }
                    add(
                        DiscoveredItem(
                            id = d.optNonNullString("id"),
                            name = d.optNonNullString("name", "Unknown"),
                            os = d.optNonNullString("os", "unknown"),
                            endpoint = d.optNonNullString("endpoint"),
                            fingerprint = d.optNonNullString("fingerprint"),
                            resolution = d.optNonNullString("resolution"),
                            authModes = d.optNonNullString("auth_modes"),
                            macAddr = mac,
                        ),
                    )
                }
            }
            _state.update { it.copy(discovered = list) }
            val saved = _state.value.savedPeers
            val shouldReloadSaved = list.any { disc ->
                !disc.macAddr.isNullOrBlank() && saved.any { sp ->
                    sp.macAddr != disc.macAddr && (
                        sp.endpoint == disc.endpoint ||
                            (sp.fingerprint.isNotEmpty() && sp.fingerprint == disc.fingerprint)
                        )
                }
            }
            if (shouldReloadSaved) {
                loadConfig()
            }
        }
    }

    private fun handleEventJson(raw: String) {
        runCatching {
            val o = JSONObject(raw)
            when (o.optNonNullString("type")) {
                "discovered" -> {
                    val arr = o.optJSONArray("devices") ?: JSONArray()
                    parseDiscoveredArray(arr.toString())
                }
                "connected" -> {
                    val st = _state.value.settings
                    _state.update {
                        it.copy(
                            connectDialog = null,
                            screen = AppScreen.SESSION,
                            session = SessionState(
                                audioEnabled = st.enableAudio,
                                remoteCursorMode = st.remoteCursorMode,
                                syncHostResolution = st.syncHostResolution,
                                isHevc = st.isHevc,
                            ),
                        )
                    }
                    loadConfig()
                }
                "connect_error" -> {
                    val msg = o.optNonNullString("message", "连接失败")
                    updateConnectDialog { it.copy(connecting = false, error = msg) }
                }
                "session_ready" -> {
                    _state.update { s ->
                        s.session?.let { base ->
                            s.copy(
                                session = base.copy(
                                    hostName = o.optNonNullString("host_name", "Remote"),
                                    hostOs = o.optNonNullString("host_os", ""),
                                    width = o.optInt("width", 0),
                                    height = o.optInt("height", 0),
                                    privacyActive = o.optBoolean("privacy_active", false),
                                    reconnectingAttempt = null,
                                    reconnectRemainingSecs = 0,
                                ),
                            )
                        } ?: s
                    }
                    loadConfig()
                }
                "reconnecting" -> {
                    val attempt = o.optInt("attempt", 1)
                    val remSecs = o.optInt("remaining_secs", 0)
                    val wasReconnecting = _state.value.session?.reconnectingAttempt != null
                    if (!wasReconnecting) {
                        NativeBridge.videoDecoder.prepareForReconnect()
                    }
                    viewModelScope.launch {
                        stickyModifiers.releaseAllModifiers()
                    }
                    _state.update { s ->
                        s.session?.let { sess ->
                            s.copy(
                                session = sess.copy(
                                    pendingFileOffer = null,
                                    reconnectingAttempt = attempt,
                                    reconnectRemainingSecs = remSecs,
                                ),
                            )
                        } ?: s
                    }
                }
                "reconnected" -> {
                    _state.update { s ->
                        s.session?.let { sess ->
                            s.copy(
                                session = sess.copy(
                                    reconnectingAttempt = null,
                                    reconnectRemainingSecs = 0,
                                ),
                            )
                        } ?: s
                    }
                }
                "resolution_applied" -> {
                    _state.update { s ->
                        s.session?.let {
                            s.copy(
                                session = it.copy(
                                    width = o.optInt("width", it.width),
                                    height = o.optInt("height", it.height),
                                ),
                            )
                        } ?: s
                    }
                }
                "privacy_changed" -> {
                    val enabled = o.optBoolean("enabled", false)
                    _state.update { s ->
                        s.session?.let { s.copy(session = it.copy(privacyActive = enabled)) } ?: s
                    }
                }
                "file_offer" -> {
                    val offer = FileOfferState(
                        transferId = o.optNonNullString("transfer_id"),
                        count = o.optInt("count"),
                        totalBytes = o.optLong("total_bytes"),
                    )
                    _state.update { s ->
                        s.session?.let { s.copy(session = it.copy(pendingFileOffer = offer)) } ?: s
                    }
                }
                "transfer_progress" -> {
                    if (o.optBoolean("finished", false)) {
                        val err = if (o.isNull("error")) null else o.optNonNullString("error")
                        val file = o.optNonNullString("current_file")
                        val msg = if (err != null) "传输失败: $err" else "传输完成: $file"
                        _state.update { it.copy(toastMessage = msg) }
                    }
                }
                "notice" -> {
                    _state.update { it.copy(toastMessage = o.optNonNullString("message")) }
                }
                "disconnected" -> {
                    viewModelScope.launch {
                        stickyModifiers.releaseAllModifiers()
                    }
                    NativeBridge.videoDecoder.release()
                    NativeBridge.audioPlayer.release()
                    _state.update {
                        it.copy(
                            session = null,
                            screen = AppScreen.HOME,
                            toastMessage = o.optNonNullString("reason", "连接已断开"),
                        )
                    }
                }
                "host_started" -> {
                    val ipsArr = o.optJSONArray("ips") ?: JSONArray()
                    val ips = buildList {
                        for (i in 0 until ipsArr.length()) {
                            if (!ipsArr.isNull(i)) {
                                ipsArr.optString(i).takeIf { it.isNotEmpty() }?.let(::add)
                            }
                        }
                    }
                    _state.update {
                        it.copy(
                            host = it.host.copy(
                                running = true,
                                port = o.optInt("port", 29480),
                                ips = ips,
                                fingerprint = o.optNonNullString("fingerprint"),
                                pin = o.optNonNullString("pin"),
                                error = null,
                            ),
                        )
                    }
                }
                "host_stopped" -> {
                    _state.update {
                        it.copy(
                            host = it.host.copy(running = false, connectedClient = null, privacyActive = false),
                            approvalDialog = null,
                        )
                    }
                }
                "host_approval" -> {
                    _state.update {
                        it.copy(
                            approvalDialog = ApprovalDialogState(
                                id = o.optNonNullString("id"),
                                clientName = o.optNonNullString("client_name"),
                                clientIp = o.optNonNullString("client_ip"),
                            ),
                        )
                    }
                }
                "host_client_connected" -> {
                    _state.update {
                        it.copy(host = it.host.copy(connectedClient = o.optNonNullString("name")))
                    }
                }
                "host_client_disconnected" -> {
                    _state.update {
                        it.copy(host = it.host.copy(connectedClient = null, privacyActive = false))
                    }
                }
                "host_privacy" -> {
                    _state.update {
                        it.copy(host = it.host.copy(privacyActive = o.optBoolean("active", false)))
                    }
                }
                "host_error" -> {
                    val msg = o.optNonNullString("message")
                    _state.update {
                        it.copy(host = it.host.copy(error = msg), toastMessage = msg)
                    }
                }
            }
        }
    }

    override fun onCleared() {
        NativeBridge.eventListener = null
        super.onCleared()
    }
}
