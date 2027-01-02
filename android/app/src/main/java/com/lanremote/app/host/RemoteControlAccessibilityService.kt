package com.lanremote.app.host

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.drawable.GradientDrawable
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.Toast
import com.lanremote.app.bridge.NativeBridge
import com.lanremote.app.ui.i18n.stringsFor
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * AccessibilityService providing non-root remote touch/gesture/key injection
 * and a transparent backlight-dimming overlay for privacy mode on Android 15–17.
 */
class RemoteControlAccessibilityService : AccessibilityService() {
    private val mainHandler = Handler(Looper.getMainLooper())
    private lateinit var wm: WindowManager

    private var cursorView: View? = null
    private var cursorParams: WindowManager.LayoutParams? = null
    private var curtainView: View? = null
    private var privacyActive = false
    private var savedBrightnessMode: Int? = null
    private var savedBrightness: Int? = null

    private var screenW = 1080
    private var screenH = 2400
    private var dragPath: Path? = null
    private var dragStartMs = 0L
    private var isDragging = false
    private var lastX = 0f
    private var lastY = 0f
    private var hasCursorPos = false

    override fun onServiceConnected() {
        super.onServiceConnected()
        wm = getSystemService(WINDOW_SERVICE) as WindowManager
        instance = this
        updateScreenBounds()
        NativeBridge.nativeSetPermissions(
            screenCapture = ScreenCaptureService.instance != null,
            accessibility = true,
        )
        Log.i(TAG, "RemoteControlAccessibilityService connected (${screenW}x${screenH})")
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        // Not needed for gesture injection; events are ignored for minimal CPU overhead.
    }

    override fun onInterrupt() {}

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        updateScreenBounds()
    }

    override fun onDestroy() {
        removeCurtainNow()
        removeCursorNow()
        if (instance === this) {
            instance = null
        }
        NativeBridge.nativeSetPermissions(
            screenCapture = ScreenCaptureService.instance != null,
            accessibility = false,
        )
        super.onDestroy()
    }

    private fun updateScreenBounds() {
        val b = wm.currentWindowMetrics.bounds
        screenW = b.width().coerceAtLeast(1)
        screenH = b.height().coerceAtLeast(1)
    }

    fun handleRemoteInput(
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
        if (!normX.isFinite() || !normY.isFinite() || !dx.isFinite() || !dy.isFinite()) {
            return
        }
        mainHandler.post {
            val x = (normX.coerceIn(0f, 1f) * (screenW - 1)).coerceIn(0f, (screenW - 1).toFloat())
            val y = (normY.coerceIn(0f, 1f) * (screenH - 1)).coerceIn(0f, (screenH - 1).toFloat())

            when (kind) {
                0 -> { // MouseMove
                    lastX = x
                    lastY = y
                    hasCursorPos = true
                    moveCursorOverlayOnMain(x, y)
                    if (isDragging) {
                        dragPath?.lineTo(x, y)
                    }
                }
                1 -> { // MouseButton
                    lastX = x
                    lastY = y
                    hasCursorPos = true
                    moveCursorOverlayOnMain(x, y)
                    when (button) {
                        0 -> handleLeftButton(x, y, pressed)
                        1 -> if (!pressed) performGlobalAction(GLOBAL_ACTION_BACK)
                        2 -> if (!pressed) performGlobalAction(GLOBAL_ACTION_HOME)
                        3 -> if (!pressed) performGlobalAction(GLOBAL_ACTION_BACK)
                    }
                }
                2 -> { // MouseWheel -> short vertical/horizontal scroll gesture
                    val sy = (dy * 12f).coerceIn(-screenH * 0.35f, screenH * 0.35f)
                    val sx = (dx * 12f).coerceIn(-screenW * 0.35f, screenW * 0.35f)
                    if (kotlin.math.abs(sy) > 4f || kotlin.math.abs(sx) > 4f) {
                        val cx = lastX.takeIf { it > 0f } ?: (screenW / 2f)
                        val cy = lastY.takeIf { it > 0f } ?: (screenH / 2f)
                        val tx = (cx + sx).coerceIn(10f, screenW - 10f)
                        val ty = (cy + sy).coerceIn(10f, screenH - 10f)
                        dispatchStroke(cx, cy, tx, ty, 120L)
                    }
                }
                3 -> { // Key
                    if (pressed) {
                        handleKeyDown(logicalKey, vkCode, mods)
                    }
                }
                4 -> { // Relative move (fallback cursor move)
                    if (!hasCursorPos) {
                        lastX = screenW / 2f
                        lastY = screenH / 2f
                        hasCursorPos = true
                    }
                    lastX = (lastX + dx).coerceIn(0f, (screenW - 1).toFloat())
                    lastY = (lastY + dy).coerceIn(0f, (screenH - 1).toFloat())
                    moveCursorOverlayOnMain(lastX, lastY)
                    if (isDragging) {
                        dragPath?.lineTo(lastX, lastY)
                    }
                }
                5 -> { // Relative mouse button click
                    if (!hasCursorPos) {
                        lastX = screenW / 2f
                        lastY = screenH / 2f
                        hasCursorPos = true
                    }
                    moveCursorOverlayOnMain(lastX, lastY)
                    when (button) {
                        0 -> handleLeftButton(lastX, lastY, pressed)
                        1 -> if (!pressed) performGlobalAction(GLOBAL_ACTION_BACK)
                        2 -> if (!pressed) performGlobalAction(GLOBAL_ACTION_HOME)
                        3 -> if (!pressed) performGlobalAction(GLOBAL_ACTION_BACK)
                    }
                }
            }
        }
    }

    private fun handleLeftButton(x: Float, y: Float, pressed: Boolean) {
        if (pressed) {
            isDragging = true
            dragStartMs = System.currentTimeMillis()
            dragPath = Path().apply { moveTo(x, y) }
        } else {
            val p = dragPath
            val durationMs = (System.currentTimeMillis() - dragStartMs).coerceIn(40L, 2000L)
            isDragging = false
            dragPath = null
            if (p != null) {
                p.lineTo(x, y)
                val stroke = GestureDescription.StrokeDescription(p, 0L, durationMs)
                val gesture = GestureDescription.Builder().addStroke(stroke).build()
                dispatchGesture(gesture, null, null)
            } else {
                dispatchStroke(x, y, x, y, 40L)
            }
        }
    }

    private fun dispatchStroke(x0: Float, y0: Float, x1: Float, y1: Float, durationMs: Long) {
        val p = Path().apply {
            moveTo(x0, y0)
            lineTo(x1, y1)
        }
        val gesture = GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(p, 0L, durationMs.coerceAtLeast(16L)))
            .build()
        dispatchGesture(gesture, null, null)
    }

    private fun handleKeyDown(logicalKey: String, _vkCode: Int, mods: Int) {
        val shift = (mods and 1) != 0
        val ctrl = (mods and 2) != 0
        val alt = (mods and 4) != 0
        val meta = (mods and 8) != 0
        when (logicalKey) {
            "Escape" -> performGlobalAction(GLOBAL_ACTION_BACK)
            "Home" -> performGlobalAction(GLOBAL_ACTION_HOME)
            "Tab" -> if (alt) performGlobalAction(GLOBAL_ACTION_RECENTS)
            "Backspace" -> editFocusedText { existing ->
                if (existing.isNotEmpty()) existing.dropLast(1) else ""
            }
            "Space" -> if (!ctrl && !alt && !meta) editFocusedText { "$it " }
            "Enter" -> {
                val node = rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
                node?.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.id)
            }
            else -> {
                if (ctrl || alt || meta) return
                val ch = mapLogicalKeyToText(logicalKey, shift) ?: return
                editFocusedText { "$it$ch" }
            }
        }
    }

    private fun mapLogicalKeyToText(logicalKey: String, shift: Boolean): String? = when {
        logicalKey.length == 1 && logicalKey[0] in 'A'..'Z' ->
            if (shift) logicalKey else logicalKey.lowercase()
        logicalKey.length == 1 && logicalKey[0] in 'a'..'z' ->
            if (shift) logicalKey.uppercase() else logicalKey
        logicalKey.length == 4 && logicalKey.startsWith("Num") && logicalKey[3] in '0'..'9' -> {
            val digit = logicalKey[3]
            if (!shift) digit.toString() else when (digit) {
                '1' -> "!"
                '2' -> "@"
                '3' -> "#"
                '4' -> "$"
                '5' -> "%"
                '6' -> "^"
                '7' -> "&"
                '8' -> "*"
                '9' -> "("
                '0' -> ")"
                else -> digit.toString()
            }
        }
        else -> when (logicalKey) {
            "Minus" -> if (shift) "_" else "-"
            "Equals" -> if (shift) "+" else "="
            "OpenBracket" -> if (shift) "{" else "["
            "CloseBracket" -> if (shift) "}" else "]"
            "Backslash" -> if (shift) "|" else "\\"
            "Semicolon" -> if (shift) ":" else ";"
            "Quote" -> if (shift) "\"" else "'"
            "Comma" -> if (shift) "<" else ","
            "Period" -> if (shift) ">" else "."
            "Slash" -> if (shift) "?" else "/"
            "Backtick" -> if (shift) "~" else "`"
            else -> null
        }
    }

    private fun editFocusedText(transform: (String) -> String) {
        val node = rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return
        val current = if (node.isShowingHintText) "" else (node.text?.toString() ?: "")
        val args = Bundle().apply {
            putCharSequence(
                AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
                transform(current),
            )
        }
        node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
    }

    private fun moveCursorOverlayOnMain(x: Float, y: Float) {
        try {
            if (cursorView == null) {
                val sizePx = (14 * resources.displayMetrics.density).toInt().coerceAtLeast(16)
                val v = View(this).apply {
                    background = GradientDrawable().apply {
                        shape = GradientDrawable.OVAL
                        setColor(Color.argb(210, 56, 189, 248))
                        setStroke(2, Color.WHITE)
                    }
                }
                val lp = WindowManager.LayoutParams(
                    sizePx,
                    sizePx,
                    WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
                    WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                        WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE or
                        WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
                    PixelFormat.TRANSLUCENT,
                ).apply {
                    gravity = Gravity.TOP or Gravity.START
                    this.x = (x - sizePx / 2f).toInt()
                    this.y = (y - sizePx / 2f).toInt()
                }
                wm.addView(v, lp)
                cursorView = v
                cursorParams = lp
            } else {
                val lp = cursorParams ?: return
                lp.x = (x - lp.width / 2f).toInt()
                lp.y = (y - lp.height / 2f).toInt()
                wm.updateViewLayout(cursorView, lp)
            }
        } catch (_: Exception) {
        }
    }

    private fun removeCursorNow() {
        cursorView?.let {
            try {
                wm.removeView(it)
            } catch (_: Exception) {
            }
        }
        cursorView = null
        cursorParams = null
    }

    private fun removeCursor() {
        mainHandler.post { removeCursorNow() }
    }

    fun setPrivacyCurtain(enabled: Boolean, blockLocalInput: Boolean): Boolean {
        // Non-root MediaProjection composites opaque and FLAG_SECURE overlays as black rectangles,
        // and touchable overlays block dispatchGesture(); dim physical backlight directly instead.
        val _ignored = blockLocalInput
        val applyBlock: () -> Boolean = {
            val s = stringsFor(NativeBridge.uiLanguage)
            if (enabled) {
                val canWrite = Settings.System.canWrite(this)
                var sysDimmed = false
                if (canWrite) {
                    sysDimmed = runCatching {
                        if (savedBrightness == null) {
                            savedBrightnessMode = Settings.System.getInt(
                                contentResolver,
                                Settings.System.SCREEN_BRIGHTNESS_MODE,
                                Settings.System.SCREEN_BRIGHTNESS_MODE_AUTOMATIC,
                            )
                            savedBrightness = Settings.System.getInt(
                                contentResolver,
                                Settings.System.SCREEN_BRIGHTNESS,
                                128,
                            )
                        }
                        val modeOk = Settings.System.putInt(
                            contentResolver,
                            Settings.System.SCREEN_BRIGHTNESS_MODE,
                            Settings.System.SCREEN_BRIGHTNESS_MODE_MANUAL,
                        )
                        val levelOk = Settings.System.putInt(
                            contentResolver,
                            Settings.System.SCREEN_BRIGHTNESS,
                            1,
                        )
                        Log.i(
                            TAG,
                            "Privacy mode dimmed system brightness to 1 (modeOk=$modeOk, levelOk=$levelOk, saved mode=$savedBrightnessMode, brightness=$savedBrightness)",
                        )
                        modeOk && levelOk
                    }.onFailure { e ->
                        Log.w(TAG, "Failed to dim system brightness: ${e.message}")
                    }.getOrDefault(false)
                } else {
                    Log.w(TAG, "WRITE_SETTINGS not granted; cannot override system brightness on OEM ROMs")
                }

                // Secondary transparent window brightness override for stock Android devices.
                if (curtainView == null) {
                    val dimmer = View(this).apply {
                        setBackgroundColor(Color.argb(1, 0, 0, 0))
                    }
                    val lp = WindowManager.LayoutParams(
                        WindowManager.LayoutParams.MATCH_PARENT,
                        WindowManager.LayoutParams.MATCH_PARENT,
                        WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
                        WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
                            WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS or
                            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                            WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE,
                        PixelFormat.TRANSLUCENT,
                    ).apply {
                        screenBrightness = 0.01f
                    }
                    try {
                        wm.addView(dimmer, lp)
                        curtainView = dimmer
                    } catch (e: Exception) {
                        Log.w(TAG, "Failed to apply privacy backlight dimmer: ${e.message}")
                        curtainView = null
                    }
                }
                val overlayDimmed = (curtainView != null)
                val applied = sysDimmed || overlayDimmed

                if (!applied) {
                    privacyActive = false
                    if (!canWrite) {
                        runCatching {
                            Toast.makeText(
                                this,
                                s.privacyNeedWriteSettingsToast,
                                Toast.LENGTH_SHORT,
                            ).show()
                        }
                    }
                    false
                } else {
                    if (!canWrite) {
                        runCatching {
                            Toast.makeText(
                                this,
                                s.privacyNeedWriteSettingsToast,
                                Toast.LENGTH_SHORT,
                            ).show()
                        }
                    } else if (!privacyActive && !NativeBridge.privacySilentMode) {
                        runCatching {
                            Toast.makeText(
                                this,
                                s.privacyEnabledToast,
                                Toast.LENGTH_SHORT,
                            ).show()
                        }
                    }
                    privacyActive = true
                    true
                }
            } else {
                val wasActive = privacyActive
                removeCurtainNow()
                if (wasActive && !NativeBridge.privacySilentMode) {
                    runCatching {
                        Toast.makeText(
                            this,
                            s.privacyDisabledToast,
                            Toast.LENGTH_SHORT,
                        ).show()
                    }
                }
                true
            }
        }

        if (Looper.myLooper() == Looper.getMainLooper()) {
            return applyBlock()
        }
        val ok = AtomicBoolean(false)
        val latch = CountDownLatch(1)
        val posted = mainHandler.post {
            try {
                ok.set(applyBlock())
            } finally {
                latch.countDown()
            }
        }
        if (!posted) {
            return false
        }
        return try {
            if (latch.await(1500, TimeUnit.MILLISECONDS)) ok.get() else false
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            false
        }
    }

    private fun removeCurtainNow() {
        privacyActive = false
        curtainView?.let {
            try {
                wm.removeView(it)
            } catch (_: Exception) {
            }
        }
        curtainView = null
        val prevBright = savedBrightness
        val prevMode = savedBrightnessMode
        if (prevBright != null || prevMode != null) {
            if (Settings.System.canWrite(this)) {
                runCatching {
                    // Restore brightness level before re-enabling auto-brightness mode.
                    if (prevBright != null) {
                        Settings.System.putInt(
                            contentResolver,
                            Settings.System.SCREEN_BRIGHTNESS,
                            prevBright,
                        )
                    }
                    if (prevMode != null) {
                        Settings.System.putInt(
                            contentResolver,
                            Settings.System.SCREEN_BRIGHTNESS_MODE,
                            prevMode,
                        )
                    }
                    Log.i(TAG, "Restored system brightness (mode=$prevMode, brightness=$prevBright)")
                }.onFailure { e ->
                    Log.w(TAG, "Failed to restore system brightness: ${e.message}")
                }
            }
            savedBrightness = null
            savedBrightnessMode = null
        }
    }

    fun releaseAllRemoteInput() {
        mainHandler.post {
            isDragging = false
            dragPath = null
            removeCursorNow()
        }
    }

    companion object {
        private const val TAG = "LANRemoteA11y"

        @Volatile
        var instance: RemoteControlAccessibilityService? = null
            private set

        fun isRunning(): Boolean = instance != null
    }
}
