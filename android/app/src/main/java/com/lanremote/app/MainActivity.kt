package com.lanremote.app

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Bundle
import android.provider.OpenableColumns
import android.provider.Settings
import android.view.KeyEvent
import android.view.MotionEvent
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.lanremote.app.bridge.NativeBridge
import com.lanremote.app.host.RemoteControlAccessibilityService
import com.lanremote.app.host.ScreenCaptureService
import com.lanremote.app.ui.AppScreen
import com.lanremote.app.ui.AppViewModel
import com.lanremote.app.ui.HomeScreen
import com.lanremote.app.ui.SessionScreen
import com.lanremote.app.ui.SettingsScreen
import com.lanremote.app.ui.theme.LANRemoteTheme
import com.lanremote.app.util.GamepadInputMapper
import com.lanremote.app.util.MulticastLockHelper
import java.io.File

class MainActivity : ComponentActivity() {
    private val vm: AppViewModel by viewModels()
    private lateinit var multicastLock: MulticastLockHelper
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

        NativeBridge.ensureInitialized(this)
        NativeBridge.openAccessibilitySettingsHandler = {
            runOnUiThread { openAccessibilitySettings() }
        }
        pushDisplayMetrics()
        vm.onNativeReady(RemoteControlAccessibilityService.isRunning())

        setContent {
            val state by vm.state.collectAsStateWithLifecycle()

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
                        onRequestStopHost = { ScreenCaptureService.stop(this) },
                        onOpenAccessibilitySettings = { openAccessibilitySettings() },
                    )
                    AppScreen.SESSION -> SessionScreen(
                        state = state,
                        vm = vm,
                        onPickFiles = { filePickerLauncher.launch(arrayOf("*/*")) },
                    )
                    AppScreen.SETTINGS -> SettingsScreen(state = state, vm = vm)
                }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        pushDisplayMetrics()
        vm.updateAccessibilityStatus(RemoteControlAccessibilityService.isRunning())
    }

    override fun onDestroy() {
        multicastLock.release()
        super.onDestroy()
    }

    override fun dispatchGenericMotionEvent(ev: MotionEvent): Boolean {
        if (vm.state.value.session != null && gamepadMapper.handleMotionEvent(ev)) {
            return true
        }
        return super.dispatchGenericMotionEvent(ev)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (vm.state.value.session != null) {
            if (gamepadMapper.handleKeyEvent(event)) {
                return true
            }
            if (event.action == KeyEvent.ACTION_DOWN || event.action == KeyEvent.ACTION_UP) {
                val logical = mapAndroidKeyToLogical(event)
                if (logical != null) {
                    val mods = (if (event.isShiftPressed) 1 else 0) or
                        (if (event.isCtrlPressed) 2 else 0) or
                        (if (event.isAltPressed) 4 else 0) or
                        (if (event.isMetaPressed) 8 else 0)
                    NativeBridge.nativeSendKey(
                        logical,
                        event.unicodeChar.takeIf { it > 0 } ?: 0,
                        event.action == KeyEvent.ACTION_DOWN,
                        mods,
                    )
                    return true
                }
            }
        }
        return super.dispatchKeyEvent(event)
    }

    private fun mapAndroidKeyToLogical(ev: KeyEvent): String? {
        return when (ev.keyCode) {
            KeyEvent.KEYCODE_ENTER -> "Enter"
            KeyEvent.KEYCODE_DEL -> "Backspace"
            KeyEvent.KEYCODE_TAB -> "Tab"
            KeyEvent.KEYCODE_SPACE -> "Space"
            KeyEvent.KEYCODE_ESCAPE -> "Escape"
            KeyEvent.KEYCODE_DPAD_UP -> "ArrowUp"
            KeyEvent.KEYCODE_DPAD_DOWN -> "ArrowDown"
            KeyEvent.KEYCODE_DPAD_LEFT -> "ArrowLeft"
            KeyEvent.KEYCODE_DPAD_RIGHT -> "ArrowRight"
            else -> {
                val ch = ev.unicodeChar
                if (ch in 32..126) ch.toChar().toString() else null
            }
        }
    }

    private fun pushDisplayMetrics() {
        val bounds = windowManager.currentWindowMetrics.bounds
        val hz = (display?.refreshRate ?: 60f).toInt().coerceIn(30, 240)
        val dpi = resources.configuration.densityDpi.coerceAtLeast(160)
        NativeBridge.nativeUpdateDisplayMetrics(bounds.width(), bounds.height(), hz, dpi)
    }

    private fun requestStartHost() {
        val needed = buildList {
            if (ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.POST_NOTIFICATIONS)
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

    private fun sendPickedUris(uris: List<Uri>) {
        Thread {
            val paths = mutableListOf<String>()
            val stagingDir = File(cacheDir, "outgoing").apply { mkdirs() }
            for (uri in uris) {
                val name = queryDisplayName(uri) ?: "file_${System.currentTimeMillis()}"
                val outFile = File(stagingDir, name)
                runCatching {
                    contentResolver.openInputStream(uri)?.use { input ->
                        outFile.outputStream().use { output -> input.copyTo(output) }
                    }
                    paths.add(outFile.absolutePath)
                }
            }
            if (paths.isNotEmpty()) {
                NativeBridge.nativeSendFiles(paths.toTypedArray())
            }
        }.start()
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
