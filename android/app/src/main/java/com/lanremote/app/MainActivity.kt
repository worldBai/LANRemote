package com.lanremote.app

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.provider.Settings
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.WindowManager
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import com.lanremote.app.bridge.NativeBridge
import com.lanremote.app.host.RemoteControlAccessibilityService
import com.lanremote.app.host.ScreenCaptureService
import com.lanremote.app.ui.AppScreen
import com.lanremote.app.ui.AppViewModel
import com.lanremote.app.ui.HomeScreen
import com.lanremote.app.ui.SessionScreen
import com.lanremote.app.ui.SettingsScreen
import com.lanremote.app.ui.i18n.stringsFor
import com.lanremote.app.ui.theme.LANRemoteTheme
import com.lanremote.app.util.GamepadInputMapper
import com.lanremote.app.util.LowLatencyWifiLock
import com.lanremote.app.util.MulticastLockHelper
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import java.io.File
import java.util.UUID

class MainActivity : ComponentActivity() {
    private val vm: AppViewModel by viewModels()
    private lateinit var multicastLock: MulticastLockHelper
    private lateinit var lowLatencyWifiLock: LowLatencyWifiLock
    private val gamepadMapper = GamepadInputMapper()

    private val projectionLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        if (result.resultCode == Activity.RESULT_OK && result.data != null) {
            ScreenCaptureService.start(this, result.resultCode, result.data!!)
        }
    }

    private val notifPermLauncher = registerForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions(),
    ) {
        launchMediaProjectionPrompt()
    }

    private val filePickerLauncher = registerForActivityResult(
        ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris ->
        if (uris.isNotEmpty()) {
            sendPickedUris(uris)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)

        multicastLock = MulticastLockHelper(this)
        multicastLock.acquire()
        lowLatencyWifiLock = LowLatencyWifiLock(this, "lanremote_session_ll")

        NativeBridge.ensureInitialized(this)
        NativeBridge.openAccessibilitySettingsHandler = {
            runOnUiThread { openAccessibilitySettings() }
        }
        pushDisplayMetrics()
        vm.onNativeReady(RemoteControlAccessibilityService.isRunning())
        vm.updateWriteSettingsStatus(Settings.System.canWrite(this))

        setContent {
            val state by vm.state.collectAsStateWithLifecycle()

            val gamepadActive = state.session != null &&
                state.session?.inputPaused == false &&
                state.session?.reconnectingAttempt == null
            LaunchedEffect(gamepadActive) {
                if (!gamepadActive) {
                    gamepadMapper.reset()
                }
            }

            LaunchedEffect(state.screen, state.settings.fps) {
                if (state.screen == AppScreen.SESSION) {
                    lowLatencyWifiLock.acquire()
                    window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    window.attributes = window.attributes.apply {
                        preferredRefreshRate = state.settings.fps.toFloat()
                    }
                } else {
                    lowLatencyWifiLock.release()
                    window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    window.attributes = window.attributes.apply {
                        preferredRefreshRate = 0f
                    }
                }
            }

            LaunchedEffect(state.toastMessage) {
                state.toastMessage?.let { msg ->
                    Toast.makeText(this@MainActivity, msg, Toast.LENGTH_SHORT).show()
                    vm.clearToast()
                }
            }

            LANRemoteTheme(darkTheme = state.settings.darkMode) {
                when (state.screen) {
                    AppScreen.HOME -> HomeScreen(
                        state = state,
                        vm = vm,
                        onRequestStartHost = { requestStartHost() },
                        onRequestStopHost = {
                            if (ScreenCaptureService.instance != null) {
                                ScreenCaptureService.stop(this)
                            } else {
                                NativeBridge.nativeStopHost()
                            }
                        },
                        onOpenAccessibilitySettings = { openAccessibilitySettings() },
                    )
                    AppScreen.SESSION -> SessionScreen(
                        state = state,
                        vm = vm,
                        onPickFiles = { filePickerLauncher.launch(arrayOf("*/*")) },
                    )
                    AppScreen.SETTINGS -> SettingsScreen(
                        state = state,
                        vm = vm,
                        onOpenWriteSettings = { openWriteSettings() },
                    )
                }

                val s = stringsFor(state.settings.language)
                state.approvalDialog?.let { req ->
                    AlertDialog(
                        onDismissRequest = { vm.respondApproval(false) },
                        title = { Text(s.approveTitle) },
                        text = { Text("${req.clientName} (${req.clientIp})") },
                        confirmButton = {
                            Button(onClick = { vm.respondApproval(true) }) { Text(s.allow) }
                        },
                        dismissButton = {
                            TextButton(onClick = { vm.respondApproval(false) }) { Text(s.reject) }
                        },
                    )
                }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        pushDisplayMetrics()
        vm.updateAccessibilityStatus(RemoteControlAccessibilityService.isRunning())
        vm.updateWriteSettingsStatus(Settings.System.canWrite(this))
    }

    override fun onDestroy() {
        NativeBridge.openAccessibilitySettingsHandler = null
        lowLatencyWifiLock.release()
        multicastLock.release()
        super.onDestroy()
    }

    override fun dispatchGenericMotionEvent(ev: MotionEvent): Boolean {
        val sess = vm.state.value.session
        if (sess != null && !sess.inputPaused && sess.reconnectingAttempt == null &&
            gamepadMapper.handleMotionEvent(ev)
        ) {
            return true
        }
        return super.dispatchGenericMotionEvent(ev)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val sess = vm.state.value.session
        if (sess != null && !sess.inputPaused && sess.reconnectingAttempt == null) {
            if (gamepadMapper.handleKeyEvent(event)) {
                return true
            }
            if (event.action == KeyEvent.ACTION_DOWN || event.action == KeyEvent.ACTION_UP) {
                val logical = mapAndroidKeyToLogical(event)
                if (logical != null) {
                    val isModifierKey = isPhysicalModifierKey(event.keyCode)
                    val physicalMods = (if (event.isShiftPressed) 1 else 0) or
                        (if (event.isCtrlPressed) 2 else 0) or
                        (if (event.isAltPressed) 4 else 0) or
                        (if (event.isMetaPressed) 8 else 0)
                    val mods = physicalMods or vm.stickyModifiers.currentModsMask()
                    val vk = mapAndroidKeyToVk(event)
                    NativeBridge.nativeSendKey(
                        logical,
                        vk,
                        event.action == KeyEvent.ACTION_DOWN,
                        mods,
                    )
                    if (!isModifierKey && event.action == KeyEvent.ACTION_UP) {
                        vm.stickyModifiers.consumeOneShotModifiers()
                    }
                    return true
                }
            }
        }
        return super.dispatchKeyEvent(event)
    }

    private fun isPhysicalModifierKey(keyCode: Int): Boolean = when (keyCode) {
        KeyEvent.KEYCODE_SHIFT_LEFT,
        KeyEvent.KEYCODE_SHIFT_RIGHT,
        KeyEvent.KEYCODE_CTRL_LEFT,
        KeyEvent.KEYCODE_CTRL_RIGHT,
        KeyEvent.KEYCODE_ALT_LEFT,
        KeyEvent.KEYCODE_ALT_RIGHT,
        KeyEvent.KEYCODE_META_LEFT,
        KeyEvent.KEYCODE_META_RIGHT,
        -> true
        else -> false
    }

    private fun mapAndroidKeyToVk(ev: KeyEvent): Int = when (ev.keyCode) {
        in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> 0x41 + (ev.keyCode - KeyEvent.KEYCODE_A)
        in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> 0x30 + (ev.keyCode - KeyEvent.KEYCODE_0)
        in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> 0x70 + (ev.keyCode - KeyEvent.KEYCODE_F1)
        KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> 0x0D
        KeyEvent.KEYCODE_DEL -> 0x08
        KeyEvent.KEYCODE_FORWARD_DEL -> 0x2E
        KeyEvent.KEYCODE_INSERT -> 0x2D
        KeyEvent.KEYCODE_TAB -> 0x09
        KeyEvent.KEYCODE_SPACE -> 0x20
        KeyEvent.KEYCODE_ESCAPE -> 0x1B
        KeyEvent.KEYCODE_MOVE_HOME -> 0x24
        KeyEvent.KEYCODE_MOVE_END -> 0x23
        KeyEvent.KEYCODE_PAGE_UP -> 0x21
        KeyEvent.KEYCODE_PAGE_DOWN -> 0x22
        KeyEvent.KEYCODE_DPAD_LEFT -> 0x25
        KeyEvent.KEYCODE_DPAD_UP -> 0x26
        KeyEvent.KEYCODE_DPAD_RIGHT -> 0x27
        KeyEvent.KEYCODE_DPAD_DOWN -> 0x28
        KeyEvent.KEYCODE_MINUS -> 0xBD
        KeyEvent.KEYCODE_EQUALS -> 0xBB
        KeyEvent.KEYCODE_LEFT_BRACKET -> 0xDB
        KeyEvent.KEYCODE_RIGHT_BRACKET -> 0xDD
        KeyEvent.KEYCODE_BACKSLASH -> 0xDC
        KeyEvent.KEYCODE_SEMICOLON -> 0xBA
        KeyEvent.KEYCODE_APOSTROPHE -> 0xDE
        KeyEvent.KEYCODE_COMMA -> 0xBC
        KeyEvent.KEYCODE_PERIOD -> 0xBE
        KeyEvent.KEYCODE_SLASH -> 0xBF
        KeyEvent.KEYCODE_GRAVE -> 0xC0
        KeyEvent.KEYCODE_SHIFT_LEFT -> 0xA0
        KeyEvent.KEYCODE_SHIFT_RIGHT -> 0xA1
        KeyEvent.KEYCODE_CTRL_LEFT -> 0xA2
        KeyEvent.KEYCODE_CTRL_RIGHT -> 0xA3
        KeyEvent.KEYCODE_ALT_LEFT -> 0xA4
        KeyEvent.KEYCODE_ALT_RIGHT -> 0xA5
        KeyEvent.KEYCODE_META_LEFT -> 0x5B
        KeyEvent.KEYCODE_META_RIGHT -> 0x5C
        KeyEvent.KEYCODE_CAPS_LOCK -> 0x14
        else -> 0
    }

    private fun mapAndroidKeyToLogical(ev: KeyEvent): String? = when (ev.keyCode) {
        in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> ('A' + (ev.keyCode - KeyEvent.KEYCODE_A)).toString()
        in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> "Num${ev.keyCode - KeyEvent.KEYCODE_0}"
        in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> "F${ev.keyCode - KeyEvent.KEYCODE_F1 + 1}"
        KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> "Enter"
        KeyEvent.KEYCODE_DEL -> "Backspace"
        KeyEvent.KEYCODE_FORWARD_DEL -> "Delete"
        KeyEvent.KEYCODE_INSERT -> "Insert"
        KeyEvent.KEYCODE_TAB -> "Tab"
        KeyEvent.KEYCODE_SPACE -> "Space"
        KeyEvent.KEYCODE_ESCAPE -> "Escape"
        KeyEvent.KEYCODE_MOVE_HOME -> "Home"
        KeyEvent.KEYCODE_MOVE_END -> "End"
        KeyEvent.KEYCODE_PAGE_UP -> "PageUp"
        KeyEvent.KEYCODE_PAGE_DOWN -> "PageDown"
        KeyEvent.KEYCODE_DPAD_UP -> "ArrowUp"
        KeyEvent.KEYCODE_DPAD_DOWN -> "ArrowDown"
        KeyEvent.KEYCODE_DPAD_LEFT -> "ArrowLeft"
        KeyEvent.KEYCODE_DPAD_RIGHT -> "ArrowRight"
        KeyEvent.KEYCODE_MINUS -> "Minus"
        KeyEvent.KEYCODE_EQUALS -> "Equals"
        KeyEvent.KEYCODE_LEFT_BRACKET -> "OpenBracket"
        KeyEvent.KEYCODE_RIGHT_BRACKET -> "CloseBracket"
        KeyEvent.KEYCODE_BACKSLASH -> "Backslash"
        KeyEvent.KEYCODE_SEMICOLON -> "Semicolon"
        KeyEvent.KEYCODE_APOSTROPHE -> "Quote"
        KeyEvent.KEYCODE_COMMA -> "Comma"
        KeyEvent.KEYCODE_PERIOD -> "Period"
        KeyEvent.KEYCODE_SLASH -> "Slash"
        KeyEvent.KEYCODE_GRAVE -> "Backtick"
        KeyEvent.KEYCODE_SHIFT_LEFT -> "ShiftLeft"
        KeyEvent.KEYCODE_SHIFT_RIGHT -> "ShiftRight"
        KeyEvent.KEYCODE_CTRL_LEFT -> "ControlLeft"
        KeyEvent.KEYCODE_CTRL_RIGHT -> "ControlRight"
        KeyEvent.KEYCODE_ALT_LEFT -> "AltLeft"
        KeyEvent.KEYCODE_ALT_RIGHT -> "AltRight"
        KeyEvent.KEYCODE_META_LEFT -> "MetaLeft"
        KeyEvent.KEYCODE_META_RIGHT -> "MetaRight"
        KeyEvent.KEYCODE_CAPS_LOCK -> "CapsLock"
        else -> null
    }

    private fun pushDisplayMetrics() {
        val bounds = windowManager.currentWindowMetrics.bounds
        val hz = (display?.refreshRate ?: 60f).toInt().coerceIn(30, 240)
        val dpi = resources.configuration.densityDpi.coerceAtLeast(160)
        vm.updateControllerDisplaySize(bounds.width(), bounds.height())
        NativeBridge.nativeUpdateDisplayMetrics(bounds.width(), bounds.height(), hz, dpi)
    }

    private fun requestStartHost() {
        val needed = buildList {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.POST_NOTIFICATIONS)
                != PackageManager.PERMISSION_GRANTED
            ) {
                add(Manifest.permission.POST_NOTIFICATIONS)
            }
            if (ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.RECORD_AUDIO)
                != PackageManager.PERMISSION_GRANTED
            ) {
                add(Manifest.permission.RECORD_AUDIO)
            }
        }
        if (needed.isNotEmpty()) {
            notifPermLauncher.launch(needed.toTypedArray())
        } else {
            launchMediaProjectionPrompt()
        }
    }

    private fun launchMediaProjectionPrompt() {
        val mgr = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        projectionLauncher.launch(mgr.createScreenCaptureIntent())
    }

    private fun openAccessibilitySettings() {
        startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
    }

    private fun openWriteSettings() {
        val pkgIntent = Intent(
            Settings.ACTION_MANAGE_WRITE_SETTINGS,
            Uri.parse("package:$packageName"),
        )
        runCatching { startActivity(pkgIntent) }
            .onFailure {
                runCatching { startActivity(Intent(Settings.ACTION_MANAGE_WRITE_SETTINGS)) }
            }
    }

    private fun sendPickedUris(uris: List<Uri>) {
        lifecycleScope.launch(Dispatchers.IO) {
            val paths = mutableListOf<String>()
            val baseDir = File(cacheDir, "outgoing").apply { mkdirs() }
            val cutoffMs = System.currentTimeMillis() - 60L * 60L * 1000L
            baseDir.listFiles()?.forEach { child ->
                if (child.isDirectory && child.lastModified() < cutoffMs) {
                    runCatching { child.deleteRecursively() }
                }
            }
            val batchDir = File(baseDir, UUID.randomUUID().toString()).apply { mkdirs() }
            val batchPrefix = runCatching { batchDir.canonicalPath + File.separator }.getOrNull()
                ?: return@launch
            uris.forEachIndexed { index, uri ->
                val rawName = queryDisplayName(uri)
                    ?.replace('/', '_')
                    ?.replace('\\', '_')
                    ?.filter { it.code >= 0x20 && it.code != 0x7F }
                    ?.trim()
                val safeName = if (rawName.isNullOrBlank() || rawName == "." || rawName == "..") {
                    "file_${System.currentTimeMillis()}_$index"
                } else {
                    rawName
                }
                runCatching {
                    val slotDir = File(batchDir, index.toString()).apply { mkdirs() }
                    val outFile = File(slotDir, safeName)
                    if (!outFile.canonicalPath.startsWith(batchPrefix)) {
                        return@runCatching
                    }
                    val stream = contentResolver.openInputStream(uri) ?: return@runCatching
                    stream.use { input ->
                        outFile.outputStream().use { output -> input.copyTo(output) }
                    }
                    paths.add(outFile.absolutePath)
                }
            }
            if (paths.isNotEmpty()) {
                NativeBridge.nativeSendFiles(paths.toTypedArray())
            }
        }
    }

    private fun queryDisplayName(uri: Uri): String? {
        return runCatching {
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
                ?.use { c ->
                    if (c.moveToFirst()) c.getString(0) else null
                }
        }.getOrNull()
    }
}
