package com.lanremote.app.ui

import android.os.SystemClock
import android.view.inputmethod.InputMethodManager
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ChevronLeft
import androidx.compose.material.icons.rounded.Keyboard
import androidx.compose.material.icons.rounded.KeyboardHide
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import com.lanremote.app.bridge.NativeBridge
import com.lanremote.app.ui.theme.StatusAmber
import com.lanremote.app.ui.theme.StatusGreen

private const val MOD_SHIFT = 1
private const val MOD_CTRL = 2
private const val MOD_ALT = 4
private const val MOD_META = 8
private const val DOUBLE_TAP_WINDOW_MS = 380L
private const val IME_SENTINEL = "\u200B"

enum class StickyModState {
    OFF,
    ONE_SHOT,
    LOCKED,
}

private data class ModKeySpec(
    val id: String,
    val label: String,
    val logicalKey: String,
    val vkCode: Int,
    val bit: Int,
)

private data class TapKeySpec(
    val label: String,
    val logicalKey: String,
    val vkCode: Int,
    val forcedMods: Int = 0,
)

private val MOD_KEYS = listOf(
    ModKeySpec("ctrl", "Ctrl", "ControlLeft", 0xA2, MOD_CTRL),
    ModKeySpec("alt", "Alt", "AltLeft", 0xA4, MOD_ALT),
    ModKeySpec("shift", "Shift", "ShiftLeft", 0xA0, MOD_SHIFT),
    ModKeySpec("meta", "Win", "MetaLeft", 0x5B, MOD_META),
)

private val TAP_KEYS = listOf(
    TapKeySpec("Esc", "Escape", 0x1B),
    TapKeySpec("Tab", "Tab", 0x09),
    TapKeySpec("Del", "Delete", 0x2E),
    TapKeySpec("Bksp", "Backspace", 0x08),
    TapKeySpec("Enter", "Enter", 0x0D),
    TapKeySpec("←", "ArrowLeft", 0x25),
    TapKeySpec("↑", "ArrowUp", 0x26),
    TapKeySpec("↓", "ArrowDown", 0x28),
    TapKeySpec("→", "ArrowRight", 0x27),
    TapKeySpec("Home", "Home", 0x24),
    TapKeySpec("End", "End", 0x23),
    TapKeySpec("PgUp", "PageUp", 0x21),
    TapKeySpec("PgDn", "PageDown", 0x22),
    TapKeySpec("^C", "C", 0x43, MOD_CTRL),
    TapKeySpec("^V", "V", 0x56, MOD_CTRL),
    TapKeySpec("^Z", "Z", 0x5A, MOD_CTRL),
    TapKeySpec("^A", "A", 0x41, MOD_CTRL),
    TapKeySpec("^S", "S", 0x53, MOD_CTRL),
    TapKeySpec("F1", "F1", 0x70),
    TapKeySpec("F2", "F2", 0x71),
    TapKeySpec("F3", "F3", 0x72),
    TapKeySpec("F4", "F4", 0x73),
    TapKeySpec("F5", "F5", 0x74),
    TapKeySpec("F6", "F6", 0x75),
    TapKeySpec("F7", "F7", 0x76),
    TapKeySpec("F8", "F8", 0x77),
    TapKeySpec("F9", "F9", 0x78),
    TapKeySpec("F10", "F10", 0x79),
    TapKeySpec("F11", "F11", 0x7A),
    TapKeySpec("F12", "F12", 0x7B),
)

/**
 * Shared sticky modifier state controller across `FloatingShortcutBar` virtual keys and
 * `MainActivity.dispatchKeyEvent` hardware/IME `KeyEvent` forwarding (main UI thread).
 */
class StickyModifiersController {
    private val modStates = mutableStateMapOf<String, StickyModState>().apply {
        MOD_KEYS.forEach { put(it.id, StickyModState.OFF) }
    }
    private val lastTapTimes = HashMap<String, Long>()

    fun stateOf(id: String): StickyModState = modStates[id] ?: StickyModState.OFF

    fun currentModsMask(): Int {
        var mask = 0
        for (spec in MOD_KEYS) {
            if ((modStates[spec.id] ?: StickyModState.OFF) != StickyModState.OFF) {
                mask = mask or spec.bit
            }
        }
        return mask
    }

    private fun releaseModifier(spec: ModKeySpec) {
        val cur = modStates[spec.id] ?: StickyModState.OFF
        if (cur != StickyModState.OFF) {
            modStates[spec.id] = StickyModState.OFF
            NativeBridge.nativeSendKey(spec.logicalKey, spec.vkCode, false, currentModsMask())
        }
    }

    fun onModifierTapped(id: String, inputPaused: Boolean) {
        if (inputPaused) return
        val spec = MOD_KEYS.firstOrNull { it.id == id } ?: return
        val st = modStates[spec.id] ?: StickyModState.OFF
        val now = SystemClock.elapsedRealtime()
        val prevTap = lastTapTimes[spec.id] ?: 0L
        lastTapTimes[spec.id] = now
        when (st) {
            StickyModState.OFF -> {
                modStates[spec.id] = StickyModState.ONE_SHOT
                NativeBridge.nativeSendKey(
                    spec.logicalKey,
                    spec.vkCode,
                    true,
                    currentModsMask(),
                )
            }
            StickyModState.ONE_SHOT -> {
                if (now - prevTap <= DOUBLE_TAP_WINDOW_MS) {
                    modStates[spec.id] = StickyModState.LOCKED
                } else {
                    releaseModifier(spec)
                }
            }
            StickyModState.LOCKED -> {
                releaseModifier(spec)
            }
        }
    }

    fun consumeOneShotModifiers() {
        for (spec in MOD_KEYS) {
            if (modStates[spec.id] == StickyModState.ONE_SHOT) {
                releaseModifier(spec)
            }
        }
    }

    fun releaseAllModifiers() {
        for (spec in MOD_KEYS) {
            releaseModifier(spec)
        }
    }
}

/**
 * Translucent collapsible shortcut capsule for mobile remote desktop sessions.
 * Supports single-tap one-shot and double-tap locked modifiers plus soft-IME key forwarding.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun FloatingShortcutBar(
    inputPaused: Boolean,
    stickyModifiers: StickyModifiersController,
    modifier: Modifier = Modifier,
) {
    var expanded by remember { mutableStateOf(true) }
    val imeVisible = WindowInsets.isImeVisible
    var imeValue by remember { mutableStateOf(TextFieldValue(IME_SENTINEL, TextRange(1))) }
    val focusRequester = remember { FocusRequester() }
    val keyboardController = LocalSoftwareKeyboardController.current
    val context = LocalContext.current
    val rootView = LocalView.current

    // Never leave held modifiers stuck on the remote host when pausing input or leaving session.
    LaunchedEffect(inputPaused) {
        if (inputPaused) {
            stickyModifiers.releaseAllModifiers()
        }
    }
    DisposableEffect(stickyModifiers) {
        onDispose {
            stickyModifiers.releaseAllModifiers()
        }
    }

    fun sendTapKey(logicalKey: String, vkCode: Int, extraMods: Int = 0) {
        if (inputPaused) return
        // Ensure any extra modifier (e.g. Ctrl in ^C macro) is momentarily held if not already active.
        val stickyMask = stickyModifiers.currentModsMask()
        val combinedMask = stickyMask or extraMods
        val tempCtrl = (extraMods and MOD_CTRL) != 0 && (stickyMask and MOD_CTRL) == 0
        val tempShift = (extraMods and MOD_SHIFT) != 0 && (stickyMask and MOD_SHIFT) == 0
        if (tempCtrl) {
            NativeBridge.nativeSendKey("ControlLeft", 0xA2, true, combinedMask)
        }
        if (tempShift) {
            NativeBridge.nativeSendKey("ShiftLeft", 0xA0, true, combinedMask)
        }
        NativeBridge.nativeSendKey(logicalKey, vkCode, true, combinedMask)
        NativeBridge.nativeSendKey(logicalKey, vkCode, false, combinedMask)
        if (tempShift) {
            NativeBridge.nativeSendKey("ShiftLeft", 0xA0, false, stickyMask)
        }
        if (tempCtrl) {
            NativeBridge.nativeSendKey("ControlLeft", 0xA2, false, stickyMask)
        }
        stickyModifiers.consumeOneShotModifiers()
    }

    fun forwardTypedChar(ch: Char) {
        mapCharToKey(ch)?.let { (logical, vk, needsShift) ->
            sendTapKey(logical, vk, if (needsShift) MOD_SHIFT else 0)
        }
    }

    // Hidden 1dp text sink capturing soft-IME character commits and backspace on devices where
    // LatinIME commits text via InputConnection instead of hardware KeyEvents.
    Box(modifier = modifier) {
        BasicTextField(
            value = imeValue,
            onValueChange = { next ->
                if (!next.text.contains('\u200B')) {
                    sendTapKey("Backspace", 0x08)
                }
                val inserted = next.text.filter { it != '\u200B' }
                for (c in inserted) {
                    if (c == '\n' || c == '\r') {
                        sendTapKey("Enter", 0x0D)
                    } else {
                        forwardTypedChar(c)
                    }
                }
                imeValue = TextFieldValue(IME_SENTINEL, TextRange(1))
            },
            keyboardOptions = KeyboardOptions(
                capitalization = KeyboardCapitalization.None,
                autoCorrectEnabled = false,
                keyboardType = KeyboardType.Ascii,
                imeAction = ImeAction.Send,
            ),
            keyboardActions = KeyboardActions(
                onSend = { sendTapKey("Enter", 0x0D) },
                onDone = { sendTapKey("Enter", 0x0D) },
            ),
            modifier = Modifier
                .size(1.dp)
                .alpha(0f)
                .focusRequester(focusRequester),
        )

        if (!expanded) {
            Surface(
                shape = CircleShape,
                color = Color(0xCC0D1117),
                modifier = Modifier.border(1.dp, Color.White.copy(alpha = 0.16f), CircleShape),
            ) {
                IconButton(
                    onClick = { expanded = true },
                    modifier = Modifier.size(38.dp),
                ) {
                    Icon(
                        Icons.Rounded.Keyboard,
                        contentDescription = null,
                        tint = if (stickyModifiers.currentModsMask() != 0) StatusAmber else Color.White,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
        } else {
            Surface(
                shape = RoundedCornerShape(999.dp),
                color = Color(0xD90D1117),
                modifier = Modifier.border(1.dp, Color.White.copy(alpha = 0.14f), RoundedCornerShape(999.dp)),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 6.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    IconButton(
                        onClick = { expanded = false },
                        modifier = Modifier.size(30.dp),
                    ) {
                        Icon(
                            Icons.Rounded.ChevronLeft,
                            contentDescription = null,
                            tint = Color.LightGray,
                            modifier = Modifier.size(18.dp),
                        )
                    }

                    Row(
                        modifier = Modifier
                            .weight(1f, fill = false)
                            .horizontalScroll(rememberScrollState()),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        MOD_KEYS.forEach { spec ->
                            val st = stickyModifiers.stateOf(spec.id)
                            ModifierPill(
                                label = spec.label,
                                state = st,
                                onClick = { stickyModifiers.onModifierTapped(spec.id, inputPaused) },
                            )
                        }

                        Box(
                            modifier = Modifier
                                .width(1.dp)
                                .height(18.dp)
                                .background(Color.White.copy(alpha = 0.18f)),
                        )

                        TAP_KEYS.forEach { key ->
                            KeyChip(
                                label = key.label,
                                onClick = { sendTapKey(key.logicalKey, key.vkCode, key.forcedMods) },
                            )
                        }
                    }

                    IconButton(
                        onClick = {
                            val imm = context.getSystemService(InputMethodManager::class.java)
                            if (imeVisible) {
                                keyboardController?.hide()
                                imm?.hideSoftInputFromWindow(rootView.windowToken, 0)
                            } else {
                                focusRequester.requestFocus()
                                keyboardController?.show()
                                imm?.showSoftInput(rootView, 0)
                            }
                        },
                        modifier = Modifier.size(32.dp),
                    ) {
                        Icon(
                            if (imeVisible) Icons.Rounded.KeyboardHide else Icons.Rounded.Keyboard,
                            contentDescription = null,
                            tint = if (imeVisible) StatusGreen else Color.White,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun ModifierPill(
    label: String,
    state: StickyModState,
    onClick: () -> Unit,
) {
    val bg = when (state) {
        StickyModState.OFF -> Color.White.copy(alpha = 0.08f)
        StickyModState.ONE_SHOT -> StatusAmber.copy(alpha = 0.22f)
        StickyModState.LOCKED -> StatusAmber
    }
    val borderCol = when (state) {
        StickyModState.OFF -> Color.White.copy(alpha = 0.16f)
        StickyModState.ONE_SHOT -> StatusAmber
        StickyModState.LOCKED -> StatusAmber
    }
    val fg = when (state) {
        StickyModState.LOCKED -> Color(0xFF0D1117)
        StickyModState.ONE_SHOT -> StatusAmber
        StickyModState.OFF -> Color.White
    }
    Box(
        modifier = Modifier
            .height(28.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(bg)
            .border(1.dp, borderCol, RoundedCornerShape(8.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 9.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = label,
            color = fg,
            fontFamily = FontFamily.Monospace,
            fontWeight = if (state != StickyModState.OFF) FontWeight.Bold else FontWeight.Medium,
            style = MaterialTheme.typography.labelSmall,
        )
    }
}

@Composable
private fun KeyChip(
    label: String,
    onClick: () -> Unit,
) {
    Box(
        modifier = Modifier
            .height(28.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(Color.White.copy(alpha = 0.09f))
            .clickable(onClick = onClick)
            .padding(horizontal = 9.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = label,
            color = Color.White,
            fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.labelSmall,
        )
    }
}

private fun mapCharToKey(ch: Char): Triple<String, Int, Boolean>? = when (ch) {
    in 'a'..'z' -> {
        val off = ch - 'a'
        Triple(('A' + off).toString(), 0x41 + off, false)
    }
    in 'A'..'Z' -> {
        val off = ch - 'A'
        Triple(('A' + off).toString(), 0x41 + off, true)
    }
    in '0'..'9' -> {
        val off = ch - '0'
        Triple("Num$off", 0x30 + off, false)
    }
    ' ' -> Triple("Space", 0x20, false)
    '\n', '\r' -> Triple("Enter", 0x0D, false)
    '\t' -> Triple("Tab", 0x09, false)
    '-' -> Triple("Minus", 0xBD, false)
    '_' -> Triple("Minus", 0xBD, true)
    '=' -> Triple("Equals", 0xBB, false)
    '+' -> Triple("Equals", 0xBB, true)
    '[' -> Triple("OpenBracket", 0xDB, false)
    '{' -> Triple("OpenBracket", 0xDB, true)
    ']' -> Triple("CloseBracket", 0xDD, false)
    '}' -> Triple("CloseBracket", 0xDD, true)
    '\\' -> Triple("Backslash", 0xDC, false)
    '|' -> Triple("Backslash", 0xDC, true)
    ';' -> Triple("Semicolon", 0xBA, false)
    ':' -> Triple("Semicolon", 0xBA, true)
    '\'' -> Triple("Quote", 0xDE, false)
    '"' -> Triple("Quote", 0xDE, true)
    ',' -> Triple("Comma", 0xBC, false)
    '<' -> Triple("Comma", 0xBC, true)
    '.' -> Triple("Period", 0xBE, false)
    '>' -> Triple("Period", 0xBE, true)
    '/' -> Triple("Slash", 0xBF, false)
    '?' -> Triple("Slash", 0xBF, true)
    '`' -> Triple("Backtick", 0xC0, false)
    '~' -> Triple("Backtick", 0xC0, true)
    '!' -> Triple("Num1", 0x31, true)
    '@' -> Triple("Num2", 0x32, true)
    '#' -> Triple("Num3", 0x33, true)
    '$' -> Triple("Num4", 0x34, true)
    '%' -> Triple("Num5", 0x35, true)
    '^' -> Triple("Num6", 0x36, true)
    '&' -> Triple("Num7", 0x37, true)
    '*' -> Triple("Num8", 0x38, true)
    '(' -> Triple("Num9", 0x39, true)
    ')' -> Triple("Num0", 0x30, true)
    else -> null
}
