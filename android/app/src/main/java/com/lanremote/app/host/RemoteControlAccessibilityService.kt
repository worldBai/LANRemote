package com.lanremote.app.host

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.graphics.Color
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.drawable.GradientDrawable
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import com.lanremote.app.bridge.NativeBridge

/**
 * AccessibilityService providing non-root remote touch/gesture/key injection
 * and a full-screen privacy blackout overlay curtain on Android 15–17.
 */
class RemoteControlAccessibilityService : AccessibilityService() {
    private val mainHandler = Handler(Looper.getMainLooper())
    private lateinit var wm: WindowManager

    private var cursorView: View? = null
    private var cursorParams: WindowManager.LayoutParams? = null
    private var curtainView: View? = null
    private var lastTapCount = 0
    private var lastTapMs = 0L

    private var screenW = 1080
    private var screenH = 2400
    private var dragPath: Path? = null
    private var isDragging = false
    private var lastX = 0f
    private var lastY = 0f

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

    override fun onDestroy() {
        removeCurtain()
        removeCursor()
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
        updateScreenBounds()
        val x = (normX.coerceIn(0f, 1f) * (screenW - 1)).coerceIn(0f, (screenW - 1).toFloat())
        val y = (normY.coerceIn(0f, 1f) * (screenH - 1)).coerceIn(0f, (screenH - 1).toFloat())

        when (kind) {
            0 -> { // MouseMove
                lastX = x
                lastY = y
                moveCursorOverlay(x, y)
                if (isDragging) {
                    dragPath?.lineTo(x, y)
                }
            }
            1 -> { // MouseButton
                lastX = x
                lastY = y
                moveCursorOverlay(x, y)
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
                lastX = (lastX + dx).coerceIn(0f, (screenW - 1).toFloat())
                lastY = (lastY + dy).coerceIn(0f, (screenH - 1).toFloat())
                moveCursorOverlay(lastX, lastY)
            }
        }
    }

    private fun handleLeftButton(x: Float, y: Float, pressed: Boolean) {
        if (pressed) {
            isDragging = true
            dragPath = Path().apply { moveTo(x, y) }
        } else {
            val p = dragPath
            isDragging = false
            dragPath = null
            if (p != null) {
                p.lineTo(x, y)
                val stroke = GestureDescription.StrokeDescription(p, 0L, 90L)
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

    private fun handleKeyDown(logicalKey: String, vkCode: Int, mods: Int) {
        val alt = (mods and 4) != 0
        when (logicalKey) {
            "Escape" -> performGlobalAction(GLOBAL_ACTION_BACK)
            "Home" -> performGlobalAction(GLOBAL_ACTION_HOME)
            "Tab" -> if (alt) performGlobalAction(GLOBAL_ACTION_RECENTS)
            "Backspace" -> editFocusedText { existing ->
                if (existing.isNotEmpty()) existing.dropLast(1) else ""
            }
            "Space" -> editFocusedText { "$it " }
            "Enter" -> {
                val node = rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
                node?.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.id)
            }
            else -> {
                val ch = when {
                    logicalKey.length == 1 -> logicalKey
                    vkCode in 32..126 -> vkCode.toChar().toString()
                    else -> null
                }
                if (ch != null) {
                    val out = if ((mods and 1) != 0) ch.uppercase() else ch.lowercase()
                    editFocusedText { "$it$out" }
                }
            }
        }
    }

    private fun editFocusedText(transform: (String) -> String) {
        val node = rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return
        val current = node.text?.toString() ?: ""
        val args = Bundle().apply {
            putCharSequence(
                AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
                transform(current),
            )
        }
        node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
    }

    private fun moveCursorOverlay(x: Float, y: Float) {
        mainHandler.post {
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
                    val lp = cursorParams ?: return@post
                    lp.x = (x - lp.width / 2f).toInt()
                    lp.y = (y - lp.height / 2f).toInt()
                    wm.updateViewLayout(cursorView, lp)
                }
            } catch (_: Exception) {
            }
        }
    }

    private fun removeCursor() {
        mainHandler.post {
            cursorView?.let {
                try {
                    wm.removeView(it)
                } catch (_: Exception) {
                }
            }
            cursorView = null
            cursorParams = null
        }
    }

    fun setPrivacyCurtain(enabled: Boolean, blockLocalInput: Boolean) {
        mainHandler.post {
            if (enabled) {
                if (curtainView != null) return@post
                val flags = WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
                    WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS or
                    WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                    if (blockLocalInput) 0 else WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE
                val v = View(this).apply {
                    setBackgroundColor(Color.BLACK)
                    if (blockLocalInput) {
                        setOnClickListener {
                            val now = System.currentTimeMillis()
                            if (now - lastTapMs < 600) {
                                lastTapCount++
                                if (lastTapCount >= 3) {
                                    lastTapCount = 0
                                    removeCurtain()
                                }
                            } else {
                                lastTapCount = 1
                            }
                            lastTapMs = now
                        }
                    }
                }
                val lp = WindowManager.LayoutParams(
                    WindowManager.LayoutParams.MATCH_PARENT,
                    WindowManager.LayoutParams.MATCH_PARENT,
                    WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
                    flags,
                    PixelFormat.OPAQUE,
                ).apply {
                    screenBrightness = 0.01f
                }
                try {
                    wm.addView(v, lp)
                    curtainView = v
                } catch (e: Exception) {
                    Log.w(TAG, "Failed to show privacy curtain: ${e.message}")
                }
            } else {
                removeCurtain()
            }
        }
    }

    private fun removeCurtain() {
        mainHandler.post {
            curtainView?.let {
                try {
                    wm.removeView(it)
                } catch (_: Exception) {
                }
            }
            curtainView = null
        }
    }

    fun releaseAllRemoteInput() {
        isDragging = false
        dragPath = null
        removeCursor()
    }

    companion object {
        private const val TAG = "LANRemoteA11y"

        @Volatile
        var instance: RemoteControlAccessibilityService? = null
            private set

        fun isRunning(): Boolean = instance != null
    }
}
