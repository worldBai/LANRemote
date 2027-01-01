package com.lanremote.app.ui

import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.VolumeOff
import androidx.compose.material.icons.automirrored.rounded.VolumeUp
import androidx.compose.material.icons.rounded.CallEnd
import androidx.compose.material.icons.rounded.FileUpload
import androidx.compose.material.icons.rounded.MoreVert
import androidx.compose.material.icons.rounded.Mouse
import androidx.compose.material.icons.rounded.TouchApp
import androidx.compose.material.icons.rounded.VisibilityOff
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.PointerType
import androidx.compose.ui.input.pointer.isSecondaryPressed
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import com.lanremote.app.bridge.NativeBridge
import com.lanremote.app.ui.i18n.stringsFor
import com.lanremote.app.ui.theme.StatusAmber
import com.lanremote.app.ui.theme.StatusGreen
import com.lanremote.app.ui.theme.StatusRed
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
fun SessionScreen(
    state: AppUiState,
    vm: AppViewModel,
    onPickFiles: () -> Unit,
) {
    val sess = state.session ?: return
    val s = stringsFor(state.settings.language)
    var showMenu by remember { mutableStateOf(false) }
    var cursorNormX by remember { mutableFloatStateOf(0.5f) }
    var cursorNormY by remember { mutableFloatStateOf(0.5f) }
    val targetFpsState = rememberUpdatedState(state.settings.fps.toFloat().coerceIn(30f, 120f))
    val scope = rememberCoroutineScope()

    val inputPaused = showMenu || sess.pendingFileOffer != null || sess.reconnectingAttempt != null
    val inputPausedState = rememberUpdatedState(inputPaused)

    BackHandler { showMenu = true }

    LaunchedEffect(inputPaused) {
        vm.setSessionInputPaused(inputPaused)
    }

    val frameW = (sess.telemetry.width.takeIf { it > 0 } ?: sess.width.takeIf { it > 0 } ?: 16).toFloat()
    val frameH = (sess.telemetry.height.takeIf { it > 0 } ?: sess.height.takeIf { it > 0 } ?: 9).toFloat()

    BoxWithConstraints(
        modifier = Modifier
            .fillMaxSize()
            .background(Color.Black),
    ) {
        val density = LocalDensity.current
        val availW = with(density) { maxWidth.toPx() }.coerceAtLeast(1f)
        val availH = with(density) { maxHeight.toPx() }.coerceAtLeast(1f)
        LaunchedEffect(availW, availH) {
            vm.updateControllerDisplaySize(availW.roundToInt(), availH.roundToInt())
        }
        val scale = minOf(availW / frameW, availH / frameH)
        val drawW = frameW * scale
        val drawH = frameH * scale
        val drawWDp = with(density) { drawW.toDp() }
        val drawHDp = with(density) { drawH.toDp() }

        Box(
            modifier = Modifier
                .size(drawWDp, drawHDp)
                .align(Alignment.Center)
                .pointerInput(sess.trackpadMode, drawW, drawH) {
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        if (inputPausedState.value) return@awaitEachGesture
                        val downTime = System.currentTimeMillis()
                        var totalMoved = 0f
                        var maxPointers = 1
                        var dragging = false
                        val isDirect = !sess.trackpadMode || down.type == PointerType.Mouse
                        val activeBtn = if (isDirect && currentEvent.buttons.isSecondaryPressed) 1 else 0

                        if (isDirect) {
                            cursorNormX = (down.position.x / drawW).coerceIn(0f, 1f)
                            cursorNormY = (down.position.y / drawH).coerceIn(0f, 1f)
                            NativeBridge.nativeSendMouseMove(cursorNormX, cursorNormY)
                            NativeBridge.nativeSendMouseButton(cursorNormX, cursorNormY, activeBtn, true)
                            dragging = true
                        }

                        try {
                            while (true) {
                                val ev = awaitPointerEvent()
                                if (inputPausedState.value) break
                                val pressed = ev.changes.filter { it.pressed }
                                maxPointers = maxOf(maxPointers, pressed.size)
                                if (pressed.isEmpty()) break

                                val delta = pressed.first().positionChange()
                                totalMoved += delta.getDistance()

                                if (pressed.size >= 2) {
                                    // Release any active drag before switching to two-finger scroll.
                                    if (dragging) {
                                        NativeBridge.nativeSendMouseButton(cursorNormX, cursorNormY, activeBtn, false)
                                        dragging = false
                                    }
                                    NativeBridge.nativeSendMouseWheel(delta.x * 0.25f, delta.y * 0.25f)
                                } else if (!isDirect) {
                                    cursorNormX = (cursorNormX + delta.x / drawW).coerceIn(0f, 1f)
                                    cursorNormY = (cursorNormY + delta.y / drawH).coerceIn(0f, 1f)
                                    NativeBridge.nativeSendMouseMove(cursorNormX, cursorNormY)
                                } else {
                                    val p = pressed.first().position
                                    cursorNormX = (p.x / drawW).coerceIn(0f, 1f)
                                    cursorNormY = (p.y / drawH).coerceIn(0f, 1f)
                                    NativeBridge.nativeSendMouseMove(cursorNormX, cursorNormY)
                                }
                            }
                        } finally {
                            if (dragging) {
                                NativeBridge.nativeSendMouseButton(cursorNormX, cursorNormY, activeBtn, false)
                                dragging = false
                            }
                        }

                        val elapsed = System.currentTimeMillis() - downTime
                        val tapSlopPx = maxOf(viewConfiguration.touchSlop, 12.dp.toPx())
                        if (!inputPausedState.value && !isDirect && totalMoved < tapSlopPx && elapsed < 450L) {
                            val btn = if (maxPointers >= 2) 1 else 0
                            val tapX = cursorNormX
                            val tapY = cursorNormY
                            // Give macOS apps a brief press duration so synthetic taps register reliably.
                            scope.launch {
                                NativeBridge.nativeSendMouseMove(tapX, tapY)
                                NativeBridge.nativeSendMouseButton(tapX, tapY, btn, true)
                                delay(25)
                                NativeBridge.nativeSendMouseButton(tapX, tapY, btn, false)
                            }
                        }
                    }
                },
        ) {
            AndroidView(
                factory = { ctx ->
                    SurfaceView(ctx).apply {
                        holder.addCallback(object : SurfaceHolder.Callback {
                            override fun surfaceCreated(holder: SurfaceHolder) {
                                runCatching {
                                    holder.surface.setFrameRate(
                                        targetFpsState.value,
                                        Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                                        Surface.CHANGE_FRAME_RATE_ALWAYS,
                                    )
                                }
                                NativeBridge.videoDecoder.attachSurface(holder.surface)
                                NativeBridge.nativeRequestKeyframe()
                            }

                            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                                runCatching {
                                    holder.surface.setFrameRate(
                                        targetFpsState.value,
                                        Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                                        Surface.CHANGE_FRAME_RATE_ALWAYS,
                                    )
                                }
                                NativeBridge.videoDecoder.attachSurface(holder.surface)
                            }

                            override fun surfaceDestroyed(holder: SurfaceHolder) {
                                NativeBridge.videoDecoder.attachSurface(null)
                            }
                        })
                    }
                },
                update = { sv ->
                    val sfc = sv.holder.surface
                    if (sfc != null && sfc.isValid) {
                        runCatching {
                            sfc.setFrameRate(
                                state.settings.fps.toFloat().coerceIn(30f, 120f),
                                Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                                Surface.CHANGE_FRAME_RATE_ALWAYS,
                            )
                        }
                    }
                },
                modifier = Modifier.fillMaxSize(),
            )
            if (sess.trackpadMode && !sess.remoteCursorMode) {
                val dotHalfPx = with(density) { 6.dp.toPx() }
                Box(
                    modifier = Modifier
                        .offset {
                            IntOffset(
                                x = (cursorNormX * drawW - dotHalfPx).roundToInt(),
                                y = (cursorNormY * drawH - dotHalfPx).roundToInt(),
                            )
                        }
                        .size(12.dp)
                        .background(Color.White.copy(alpha = 0.85f), CircleShape)
                        .border(1.5.dp, Color.Black.copy(alpha = 0.75f), CircleShape),
                )
            }
        }

        if (sess.telemetry.width == 0 && sess.reconnectingAttempt == null) {
            Text(
                s.waitingFrame,
                color = Color.White.copy(alpha = 0.72f),
                modifier = Modifier.align(Alignment.Center),
            )
        }

        // Translucent floating capsule HUD (fixed metric width, zero layout jitter)
        val dotColor = when {
            sess.reconnectingAttempt != null -> StatusAmber
            sess.telemetry.rttMs <= 0f -> Color.Gray
            sess.telemetry.rttMs < 15f -> StatusGreen
            sess.telemetry.rttMs < 40f -> StatusAmber
            else -> StatusRed
        }
        Column(
            modifier = Modifier
                .align(Alignment.TopCenter)
                .windowInsetsPadding(WindowInsets.safeDrawing)
                .padding(top = 8.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Surface(
                shape = RoundedCornerShape(999.dp),
                color = Color(0xCC0D1117),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(8.dp)
                            .background(dotColor, CircleShape),
                    )
                    Spacer(Modifier.width(4.dp))
                    Text(
                        text = "%3d FPS · %3d ms".format(
                            sess.telemetry.fps.toInt().coerceIn(0, 999),
                            sess.telemetry.rttMs.toInt().coerceIn(0, 999),
                        ),
                        color = Color.White,
                        fontFamily = FontFamily.Monospace,
                        style = MaterialTheme.typography.labelMedium,
                    )
                    IconButton(onClick = { vm.toggleTrackpadMode() }, modifier = Modifier.size(34.dp)) {
                        Icon(
                            if (sess.trackpadMode) Icons.Rounded.Mouse else Icons.Rounded.TouchApp,
                            contentDescription = if (sess.trackpadMode) s.touchTrackpad else s.touchDirect,
                            tint = Color.White,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                    IconButton(
                        onClick = { vm.setAudioEnabled(!sess.audioEnabled) },
                        modifier = Modifier.size(34.dp),
                    ) {
                        Icon(
                            if (sess.audioEnabled) Icons.AutoMirrored.Rounded.VolumeUp else Icons.AutoMirrored.Rounded.VolumeOff,
                            contentDescription = s.audio,
                            tint = if (sess.audioEnabled) StatusGreen else Color.LightGray,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                    IconButton(onClick = { showMenu = true }, modifier = Modifier.size(34.dp)) {
                        Icon(Icons.Rounded.MoreVert, contentDescription = null, tint = Color.White, modifier = Modifier.size(18.dp))
                    }
                    IconButton(onClick = { vm.disconnectSession() }, modifier = Modifier.size(34.dp)) {
                        Icon(Icons.Rounded.CallEnd, contentDescription = s.disconnect, tint = StatusRed, modifier = Modifier.size(18.dp))
                    }
                }
            }

            if (sess.reconnectingAttempt != null) {
                Surface(
                    shape = RoundedCornerShape(999.dp),
                    color = Color(0xD91F1605),
                    modifier = Modifier.border(
                        1.dp,
                        StatusAmber.copy(alpha = 0.72f),
                        RoundedCornerShape(999.dp),
                    ),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(7.dp)
                                .background(StatusAmber, CircleShape),
                        )
                        Text(
                            text = "${s.reconnectingStatus} (#${sess.reconnectingAttempt} · ${sess.reconnectRemainingSecs}s)",
                            color = StatusAmber,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Medium,
                            style = MaterialTheme.typography.labelSmall,
                        )
                    }
                }
            }
        }

        FloatingShortcutBar(
            inputPaused = inputPaused,
            stickyModifiers = vm.stickyModifiers,
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .windowInsetsPadding(WindowInsets.safeDrawing)
                .imePadding()
                .padding(horizontal = 12.dp, vertical = 8.dp),
        )
    }

    if (showMenu) {
        ModalBottomSheet(onDismissRequest = { showMenu = false }) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 20.dp)
                    .padding(bottom = 28.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column {
                        Text(sess.hostName, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                        val codecTag = if (sess.isHevc) "H.265" else "H.264"
                        val resTag = if (sess.telemetry.width > 0) "${sess.telemetry.width}×${sess.telemetry.height}" else "—"
                        val mbpsTag = if (state.settings.autoBitrate && sess.telemetry.targetBitrateKbps > 0) {
                            "%.1f/%.1f Mbps".format(
                                sess.telemetry.bitrateKbps / 1000f,
                                sess.telemetry.targetBitrateKbps / 1000f,
                            )
                        } else {
                            "%.1f Mbps".format(sess.telemetry.bitrateKbps / 1000f)
                        }
                        val decTag = if (sess.telemetry.decodeMs > 0f) " · %.1f ms".format(sess.telemetry.decodeMs) else ""
                        Text(
                            "$resTag · $codecTag · ${sess.telemetry.fps.toInt()} FPS · $mbpsTag$decTag",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    TextButton(onClick = {
                        showMenu = false
                        vm.disconnectSession()
                    }) {
                        Text(s.disconnect, color = StatusRed)
                    }
                }

                HorizontalDivider()

                val resHint = when (sess.resolutionPreset) {
                    "host" -> if (sess.width > 0 && sess.height > 0) "${sess.width}×${sess.height}" else null
                    "client" -> "${state.controllerWidth}×${state.controllerHeight}"
                    else -> null
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(s.resolution, style = MaterialTheme.typography.labelLarge)
                    if (resHint != null) {
                        Text(
                            resHint,
                            fontFamily = FontFamily.Monospace,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf("host" to s.hostRes, "client" to s.clientRes).forEach { (id, label) ->
                        FilterChip(
                            selected = sess.resolutionPreset == id,
                            onClick = { vm.applyResolutionPreset(id) },
                            label = { Text(label) },
                        )
                    }
                }
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    listOf(
                        "720p" to "720P",
                        "1080p" to "1080P",
                        "1440p" to "1440P",
                        "4k" to "4K",
                        "custom" to s.customRes,
                    ).forEach { (id, label) ->
                        FilterChip(
                            selected = sess.resolutionPreset == id,
                            onClick = { vm.applyResolutionPreset(id) },
                            label = { Text(label) },
                        )
                    }
                }
                if (sess.resolutionPreset == "custom") {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        OutlinedTextField(
                            value = sess.customWidth,
                            onValueChange = { vm.updateCustomResolution(it, sess.customHeight) },
                            modifier = Modifier.weight(1f),
                            singleLine = true,
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                        )
                        Text("×", color = MaterialTheme.colorScheme.onSurfaceVariant)
                        OutlinedTextField(
                            value = sess.customHeight,
                            onValueChange = { vm.updateCustomResolution(sess.customWidth, it) },
                            modifier = Modifier.weight(1f),
                            singleLine = true,
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                        )
                        Button(onClick = { vm.applyCustomResolution() }) {
                            Text(s.apply)
                        }
                    }
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(s.syncHostRes)
                    Switch(
                        checked = sess.syncHostResolution,
                        onCheckedChange = { vm.setSyncHostResolution(it) },
                    )
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(s.codec)
                    SingleChoiceSegmentedButtonRow {
                        SegmentedButton(
                            selected = !sess.isHevc,
                            onClick = { vm.setCodec(false) },
                            shape = SegmentedButtonDefaults.itemShape(0, 2),
                        ) { Text("H.264") }
                        SegmentedButton(
                            selected = sess.isHevc,
                            onClick = { vm.setCodec(true) },
                            shape = SegmentedButtonDefaults.itemShape(1, 2),
                        ) { Text("H.265") }
                    }
                }

                var draftSessionBitrateMbps by remember(state.settings.bitrateKbps) {
                    mutableFloatStateOf((state.settings.bitrateKbps / 1000f).coerceIn(4f, 80f))
                }
                Text(s.fpsLabel, style = MaterialTheme.typography.labelLarge)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf(30, 60, 90, 120).forEach { fps ->
                        FilterChip(
                            selected = state.settings.fps == fps,
                            onClick = { vm.setFps(fps) },
                            label = { Text("${fps} FPS") },
                        )
                    }
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(s.autoBitrate)
                    Switch(
                        checked = state.settings.autoBitrate,
                        onCheckedChange = { vm.setAutoBitrate(it) },
                    )
                }
                Column {
                    val sessionBitrateTitle = if (state.settings.autoBitrate) s.maxBitrateLabel else s.bitrateLabel
                    Text(
                        "$sessionBitrateTitle: ${draftSessionBitrateMbps.toInt()} Mbps",
                        style = MaterialTheme.typography.labelLarge,
                    )
                    Slider(
                        value = draftSessionBitrateMbps,
                        onValueChange = { draftSessionBitrateMbps = it },
                        onValueChangeFinished = { vm.setBitrate(draftSessionBitrateMbps.toInt() * 1000) },
                        valueRange = 4f..80f,
                    )
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(s.remoteCursor)
                    Switch(
                        checked = sess.remoteCursorMode,
                        onCheckedChange = { vm.setRemoteCursor(it) },
                    )
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Icon(Icons.Rounded.VisibilityOff, contentDescription = null, modifier = Modifier.size(18.dp))
                        Spacer(Modifier.width(8.dp))
                        Text(s.privacy)
                    }
                    Switch(
                        checked = sess.privacyActive,
                        onCheckedChange = { vm.togglePrivacy() },
                    )
                }

                Button(
                    onClick = {
                        showMenu = false
                        onPickFiles()
                    },
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(12.dp),
                ) {
                    Icon(Icons.Rounded.FileUpload, contentDescription = null, modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(8.dp))
                    Text(s.sendFile)
                }

                Spacer(Modifier.height(4.dp))
            }
        }
    }

    sess.pendingFileOffer?.let { offer ->
        AlertDialog(
            onDismissRequest = { vm.dismissFileOffer() },
            title = { Text(s.incomingFileTitle) },
            text = { Text("${offer.count} items · ${offer.totalBytes / 1024} KB") },
            confirmButton = {
                Button(onClick = { vm.acceptFileOffer(offer.transferId) }) { Text(s.accept) }
            },
            dismissButton = {
                TextButton(onClick = { vm.dismissFileOffer() }) { Text(s.cancel) }
            },
        )
    }
}
