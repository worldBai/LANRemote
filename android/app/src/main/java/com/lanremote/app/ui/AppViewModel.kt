package com.lanremote.app.ui

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.lanremote.app.bridge.NativeBridge
import com.lanremote.app.host.ScreenCaptureService
import com.lanremote.app.ui.i18n.UiLang
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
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
)

data class SavedPeerItem(
    val name: String,
    val endpoint: String,
    val os: String,
    val fingerprint: String,
    val hasSavedPassword: Boolean,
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
)

data class HostState(
    val running: Boolean = false,
    val port: Int = 29480,
    val ips: List<String> = emptyList(),
    val fingerprint: String = "",
    val pin: String = "",
    val connectedClient: String? = null,
    val accessibilityEnabled: Boolean = false,
    val error: String? = null,
)

data class SettingsState(
    val language: UiLang = UiLang.ZH_HANS,
    val fps: Int = 60,
    val bitrateKbps: Int = 20_000,
    val isHevc: Boolean = false,
    val enableAudio: Boolean = true,
    val syncHostResolution: Boolean = true,
    val remoteCursorMode: Boolean = false,
    val hasUnattendedPassword: Boolean = false,
    val darkMode: Boolean = true,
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
        loadConfig()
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
                        val decStats = NativeBridge.videoDecoder.getStats()
                        val tel = TelemetryState(
                            rttMs = o.optDouble("rtt_ms", 0.0).toFloat(),
                            fps = o.optDouble("fps", 0.0).toFloat(),
                            bitrateKbps = o.optInt("bitrate_kbps", 0),
                            decodeMs = decStats.decodeMs.takeIf { it > 0f }
                                ?: o.optDouble("decode_ms", 0.0).toFloat(),
                            width = o.optInt("width", 0),
                            height = o.optInt("height", 0),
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
                    for (i in 0 until ipsArr.length()) add(ipsArr.getString(i))
                }
                val client = o.optNonNullString("connected_client").takeIf { it.isNotEmpty() }
                _state.update {
                    it.copy(
                        host = it.host.copy(
                            running = true,
                            port = o.optInt("port", 29480),
                            ips = ips,
                            fingerprint = o.optNonNullString("fingerprint"),
                            pin = pin,
                            connectedClient = client,
                        ),
                    )
                }
            } else {
                _state.update {
                    it.copy(host = it.host.copy(running = false, connectedClient = null, pin = pin))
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

    fun loadConfig() {
        rawConfigJson = NativeBridge.nativeGetConfigJson()
        runCatching {
            val o = JSONObject(rawConfigJson)
            val savedArr = o.optJSONArray("saved_peers") ?: JSONArray()
            val savedList = buildList {
                for (i in 0 until savedArr.length()) {
                    val p = savedArr.getJSONObject(i)
                    val endpoint = p.optNonNullString("endpoint", "")
                    add(
                        SavedPeerItem(
                            name = p.optNonNullString("name", endpoint),
                            endpoint = endpoint,
                            os = p.optNonNullString("os", "unknown"),
                            fingerprint = p.optNonNullString("fingerprint", ""),
                            hasSavedPassword = p.has("saved_password_enc") && !p.isNull("saved_password_enc"),
                        ),
                    )
                }
            }
            val codecStr = o.optNonNullString("video_codec", "H264AnnexB")
            val settings = SettingsState(
                language = UiLang.fromWire(o.optNonNullString("language", "ZhHans")),
                fps = o.optInt("default_fps", 60),
                bitrateKbps = o.optInt("default_bitrate_kbps", 20_000),
                isHevc = codecStr == "H265AnnexB",
                enableAudio = o.optBoolean("enable_audio", true),
                syncHostResolution = o.optBoolean("sync_host_resolution", true),
                remoteCursorMode = o.optBoolean("remote_cursor_mode", false),
                hasUnattendedPassword = o.has("unattended_password_hash") && !o.isNull("unattended_password_hash"),
                darkMode = if (o.has("dark_mode") && !o.isNull("dark_mode")) o.optBoolean("dark_mode", true) else true,
            )
            _state.update { it.copy(settings = settings, savedPeers = savedList) }
        }
    }

    private fun saveSettings(transform: (SettingsState) -> SettingsState) {
        val next = transform(_state.value.settings)
        _state.update { it.copy(settings = next) }
        val baseJson = rawConfigJson
        viewModelScope.launch(Dispatchers.IO) {
            runCatching {
                val o = JSONObject(baseJson.ifBlank { NativeBridge.nativeGetConfigJson() })
                o.put("language", next.language.wireValue)
                o.put("default_fps", next.fps)
                o.put("default_bitrate_kbps", next.bitrateKbps)
                o.put("video_codec", if (next.isHevc) "H265AnnexB" else "H264AnnexB")
                o.put("enable_audio", next.enableAudio)
                o.put("sync_host_resolution", next.syncHostResolution)
                o.put("remote_cursor_mode", next.remoteCursorMode)
                o.put("dark_mode", next.darkMode)
                val serialized = o.toString()
                rawConfigJson = serialized
                NativeBridge.nativeSaveConfigJson(serialized)
            }
        }
    }

    fun setLanguage(lang: UiLang) = saveSettings { it.copy(language = lang) }

    fun setFps(fps: Int) {
        saveSettings { it.copy(fps = fps) }
        NativeBridge.nativeSetFps(fps)
    }

    fun setBitrate(kbps: Int) {
        saveSettings { it.copy(bitrateKbps = kbps) }
        NativeBridge.nativeSetBitrate(kbps)
    }

    fun setCodec(isHevc: Boolean) {
        saveSettings { it.copy(isHevc = isHevc) }
        NativeBridge.nativeSetCodec(isHevc)
        _state.update { s -> s.session?.let { s.copy(session = it.copy(isHevc = isHevc)) } ?: s }
    }

    fun setAudioEnabled(enabled: Boolean) {
        saveSettings { it.copy(enableAudio = enabled) }
        NativeBridge.nativeSetAudioEnabled(enabled)
        _state.update { s -> s.session?.let { s.copy(session = it.copy(audioEnabled = enabled)) } ?: s }
    }

    fun setRemoteCursor(show: Boolean) {
        saveSettings { it.copy(remoteCursorMode = show) }
        NativeBridge.nativeSetShowCursor(show)
        _state.update { s -> s.session?.let { s.copy(session = it.copy(remoteCursorMode = show)) } ?: s }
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
            if (NativeBridge.nativeSetUnattendedPassword(pwd)) {
                rawConfigJson = NativeBridge.nativeGetConfigJson()
                _state.update { it.copy(settings = it.settings.copy(hasUnattendedPassword = true)) }
            }
        }
    }

    fun clearUnattendedPassword() {
        viewModelScope.launch(Dispatchers.IO) {
            if (NativeBridge.nativeClearUnattendedPassword()) {
                rawConfigJson = NativeBridge.nativeGetConfigJson()
                _state.update { it.copy(settings = it.settings.copy(hasUnattendedPassword = false)) }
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
        val savedPwd = NativeBridge.nativeGetSavedPassword(endpoint, fingerprint)
        val hasSaved = savedPwd.isNotEmpty()
        _state.update {
            it.copy(
                connectDialog = ConnectDialogState(
                    targetName = name.ifEmpty { endpoint },
                    endpoint = endpoint,
                    fingerprint = fingerprint,
                    authMode = if (hasSaved) "password" else "pin",
                    passwordInput = savedPwd,
                    hasSavedPassword = hasSaved,
                ),
            )
        }
    }

    fun dismissConnectDialog() {
        _state.update { it.copy(connectDialog = null) }
    }

    fun cancelConnect() {
        NativeBridge.nativeCancelConnect()
        _state.update { it.copy(connectDialog = null) }
    }

    fun removeSavedPeer(endpoint: String) {
        viewModelScope.launch(Dispatchers.IO) {
            NativeBridge.nativeRemoveSavedPeer(endpoint)
            loadConfig()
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
        _state.update { s ->
            s.session?.let { s.copy(session = it.copy(inputPaused = paused)) } ?: s
        }
    }

    fun disconnectSession() {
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

    // Clamp resolution proportionally into the encoder-safe 3840x2160 ceiling with even dimensions.
    private fun clampAspectPreservingResolution(width: Int, height: Int): Pair<Int, Int> {
        var w = width.coerceAtLeast(1).toDouble()
        var h = height.coerceAtLeast(1).toDouble()
        if (w > 3840.0 || h > 2160.0) {
            val scale = minOf(3840.0 / w, 2160.0 / h)
            w = kotlin.math.round(w * scale)
            h = kotlin.math.round(h * scale)
        }
        val cw = (w.toInt().coerceIn(320, 3840)) and 1.inv()
        val ch = (h.toInt().coerceIn(240, 2160)) and 1.inv()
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
        val json = NativeBridge.nativeGetDiscoveredJson()
        parseDiscoveredArray(json)
    }

    private fun parseDiscoveredArray(json: String) {
        runCatching {
            val arr = JSONArray(json)
            val list = buildList {
                for (i in 0 until arr.length()) {
                    val d = arr.getJSONObject(i)
                    add(
                        DiscoveredItem(
                            id = d.optNonNullString("id"),
                            name = d.optNonNullString("name", "Unknown"),
                            os = d.optNonNullString("os", "unknown"),
                            endpoint = d.optNonNullString("endpoint"),
                            fingerprint = d.optNonNullString("fingerprint"),
                            resolution = d.optNonNullString("resolution"),
                            authModes = d.optNonNullString("auth_modes"),
                        ),
                    )
                }
            }
            _state.update { it.copy(discovered = list) }
        }
    }

    private fun handleEventJson(raw: String) {
        runCatching {
            val o = JSONObject(raw)
            when (o.optString("type")) {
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
                        val base = s.session ?: SessionState()
                        s.copy(
                            session = base.copy(
                                hostName = o.optNonNullString("host_name", "Remote"),
                                hostOs = o.optNonNullString("host_os", ""),
                                width = o.optInt("width", 0),
                                height = o.optInt("height", 0),
                                privacyActive = o.optBoolean("privacy_active", false),
                            ),
                        )
                    }
                    loadConfig()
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
                        for (i in 0 until ipsArr.length()) add(ipsArr.getString(i))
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
                            host = it.host.copy(running = false, connectedClient = null),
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
                    _state.update { it.copy(host = it.host.copy(connectedClient = null)) }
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
