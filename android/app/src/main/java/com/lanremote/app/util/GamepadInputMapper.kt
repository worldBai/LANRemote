package com.lanremote.app.util

import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import com.lanremote.app.bridge.NativeBridge
import kotlin.math.abs

/**
 * Maps physical Android gamepads (Xbox/PlayStation/Switch) to LANRemote datagram `0x06` state.
 */
class GamepadInputMapper {
    private var buttons: Int = 0
    private var lt: Int = 0
    private var rt: Int = 0
    private var lx: Int = 0
    private var ly: Int = 0
    private var rx: Int = 0
    private var ry: Int = 0

    fun isGamepadEvent(event: MotionEvent): Boolean {
        val src = event.source
        return (src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK ||
            (src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD
    }

    fun isGamepadKey(event: KeyEvent): Boolean {
        val src = event.source
        return (src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
            (src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK ||
            KeyEvent.isGamepadButton(event.keyCode)
    }

    fun handleKeyEvent(event: KeyEvent): Boolean {
        if (!isGamepadKey(event)) return false
        val bit = when (event.keyCode) {
            KeyEvent.KEYCODE_BUTTON_A -> 1 shl 0
            KeyEvent.KEYCODE_BUTTON_B -> 1 shl 1
            KeyEvent.KEYCODE_BUTTON_X -> 1 shl 2
            KeyEvent.KEYCODE_BUTTON_Y -> 1 shl 3
            KeyEvent.KEYCODE_BUTTON_L1 -> 1 shl 4
            KeyEvent.KEYCODE_BUTTON_R1 -> 1 shl 5
            KeyEvent.KEYCODE_BUTTON_SELECT -> 1 shl 6
            KeyEvent.KEYCODE_BUTTON_START -> 1 shl 7
            KeyEvent.KEYCODE_BUTTON_MODE -> 1 shl 8
            KeyEvent.KEYCODE_BUTTON_THUMBL -> 1 shl 9
            KeyEvent.KEYCODE_BUTTON_THUMBR -> 1 shl 10
            KeyEvent.KEYCODE_DPAD_UP -> 1 shl 11
            KeyEvent.KEYCODE_DPAD_DOWN -> 1 shl 12
            KeyEvent.KEYCODE_DPAD_LEFT -> 1 shl 13
            KeyEvent.KEYCODE_DPAD_RIGHT -> 1 shl 14
            else -> return false
        }
        buttons = if (event.action == KeyEvent.ACTION_DOWN) {
            buttons or bit
        } else {
            buttons and bit.inv()
        }
        push()
        return true
    }

    fun handleMotionEvent(event: MotionEvent): Boolean {
        if (!isGamepadEvent(event)) return false
        lx = axisToI16(event.getAxisValue(MotionEvent.AXIS_X))
        ly = axisToI16(-event.getAxisValue(MotionEvent.AXIS_Y))
        rx = axisToI16(event.getAxisValue(MotionEvent.AXIS_Z))
        ry = axisToI16(-event.getAxisValue(MotionEvent.AXIS_RZ))
        val lTrig = event.getAxisValue(MotionEvent.AXIS_LTRIGGER)
            .coerceAtLeast(event.getAxisValue(MotionEvent.AXIS_BRAKE))
        val rTrig = event.getAxisValue(MotionEvent.AXIS_RTRIGGER)
            .coerceAtLeast(event.getAxisValue(MotionEvent.AXIS_GAS))
        lt = (lTrig.coerceIn(0f, 1f) * 255f).toInt()
        rt = (rTrig.coerceIn(0f, 1f) * 255f).toInt()

        val hatX = event.getAxisValue(MotionEvent.AXIS_HAT_X)
        val hatY = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
        val dpadMask = (1 shl 11) or (1 shl 12) or (1 shl 13) or (1 shl 14)
        buttons = buttons and dpadMask.inv()
        if (hatY < -0.5f) buttons = buttons or (1 shl 11)
        if (hatY > 0.5f) buttons = buttons or (1 shl 12)
        if (hatX < -0.5f) buttons = buttons or (1 shl 13)
        if (hatX > 0.5f) buttons = buttons or (1 shl 14)
        push()
        return true
    }

    private fun axisToI16(v: Float): Int {
        val dz = if (abs(v) < 0.08f) 0f else v.coerceIn(-1f, 1f)
        return (dz * 32767f).toInt()
    }

    fun reset() {
        buttons = 0
        lt = 0
        rt = 0
        lx = 0
        ly = 0
        rx = 0
        ry = 0
        NativeBridge.nativeClearGamepads()
    }

    private fun push() {
        NativeBridge.nativeUpdateGamepad(0, buttons, lt, rt, lx, ly, rx, ry)
    }
}
