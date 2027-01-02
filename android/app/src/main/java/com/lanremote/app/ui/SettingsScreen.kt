package com.lanremote.app.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import com.lanremote.app.ui.i18n.UiLang
import com.lanremote.app.ui.i18n.stringsFor
import com.lanremote.app.ui.theme.StatusAmber
import com.lanremote.app.ui.theme.StatusGreen

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen(
    state: AppUiState,
    vm: AppViewModel,
    onOpenWriteSettings: () -> Unit = {},
) {
    val st = state.settings
    val s = stringsFor(st.language)
    var pwdInput by remember { mutableStateOf("") }
    var draftBitrateMbps by remember(st.bitrateKbps) {
        mutableFloatStateOf((st.bitrateKbps / 1000f).coerceIn(4f, 80f))
    }

    BackHandler { vm.navigateTo(AppScreen.HOME) }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .windowInsetsPadding(WindowInsets.safeDrawing),
    ) {
        TopAppBar(
            title = { Text(s.settings, fontWeight = FontWeight.SemiBold) },
            navigationIcon = {
                IconButton(onClick = { vm.navigateTo(AppScreen.HOME) }) {
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = s.back)
                }
            },
            colors = TopAppBarDefaults.topAppBarColors(
                containerColor = MaterialTheme.colorScheme.background,
            ),
        )

        LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            item {
                CardShell {
                    Text(s.language, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold)
                    Spacer(Modifier.height(10.dp))
                    SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
                        UiLang.entries.forEachIndexed { idx, lang ->
                            SegmentedButton(
                                selected = st.language == lang,
                                onClick = { vm.setLanguage(lang) },
                                shape = SegmentedButtonDefaults.itemShape(idx, UiLang.entries.size),
                            ) { Text(lang.displayName) }
                        }
                    }
                }
            }

            item {
                CardShell {
                    Text(s.fpsLabel, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold)
                    Spacer(Modifier.height(8.dp))
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        listOf(30, 60, 90, 120).forEach { fps ->
                            FilterChip(
                                selected = st.fps == fps,
                                onClick = { vm.setFps(fps) },
                                label = { Text("${fps} FPS") },
                            )
                        }
                    }
                    Spacer(Modifier.height(8.dp))
                    ToggleRow(s.autoBitrate, st.autoBitrate) { vm.setAutoBitrate(it) }
                    Spacer(Modifier.height(4.dp))
                    val bitrateTitle = if (st.autoBitrate) s.maxBitrateLabel else s.bitrateLabel
                    Text("$bitrateTitle: ${draftBitrateMbps.toInt()} Mbps", style = MaterialTheme.typography.titleSmall)
                    Slider(
                        value = draftBitrateMbps,
                        onValueChange = { draftBitrateMbps = it },
                        onValueChangeFinished = { vm.setBitrate(draftBitrateMbps.toInt() * 1000) },
                        valueRange = 4f..80f,
                    )
                    Spacer(Modifier.height(10.dp))
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(s.codec)
                        SingleChoiceSegmentedButtonRow {
                            SegmentedButton(
                                selected = !st.isHevc,
                                onClick = { vm.setCodec(false) },
                                shape = SegmentedButtonDefaults.itemShape(0, 2),
                            ) { Text("H.264") }
                            SegmentedButton(
                                selected = st.isHevc,
                                onClick = { vm.setCodec(true) },
                                shape = SegmentedButtonDefaults.itemShape(1, 2),
                            ) { Text("H.265") }
                        }
                    }
                    Spacer(Modifier.height(10.dp))
                    ToggleRow(s.syncHostRes, st.syncHostResolution) { vm.setSyncHostResolution(it) }
                    ToggleRow(s.remoteCursor, st.remoteCursorMode) { vm.setRemoteCursor(it) }
                    ToggleRow(s.audio, st.enableAudio) { vm.setAudioEnabled(it) }
                }
            }

            item {
                CardShell {
                    Text(s.hostPrivacyTitle, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold)
                    Spacer(Modifier.height(10.dp))
                    Text(s.privacyDisplayMode, style = MaterialTheme.typography.bodyMedium)
                    Spacer(Modifier.height(8.dp))
                    SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
                        SegmentedButton(
                            selected = st.privacyDisplayMode != "FullBlack",
                            onClick = { vm.setPrivacyDisplayMode("Hint") },
                            shape = SegmentedButtonDefaults.itemShape(0, 2),
                        ) { Text(s.privacyModeHint) }
                        SegmentedButton(
                            selected = st.privacyDisplayMode == "FullBlack",
                            onClick = { vm.setPrivacyDisplayMode("FullBlack") },
                            shape = SegmentedButtonDefaults.itemShape(1, 2),
                        ) { Text(s.privacyModeSilent) }
                    }
                    Spacer(Modifier.height(8.dp))
                    Text(
                        s.privacyAndroidNote,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Spacer(Modifier.height(8.dp))
                    ToggleRow(s.autoPrivacyOnConnect, st.autoPrivacyOnConnect) {
                        vm.setAutoPrivacyOnConnect(it)
                    }
                    Spacer(Modifier.height(4.dp))
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 4.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(s.writeSettingsPerm, style = MaterialTheme.typography.bodyMedium)
                            Text(
                                if (state.host.writeSettingsGranted) s.permGranted else s.permNotGranted,
                                style = MaterialTheme.typography.bodySmall,
                                color = if (state.host.writeSettingsGranted) StatusGreen else StatusAmber,
                            )
                        }
                        if (!state.host.writeSettingsGranted) {
                            TextButton(onClick = onOpenWriteSettings) {
                                Text(s.grantPerm)
                            }
                        }
                    }
                }
            }

            item {
                CardShell {
                    Text(s.unattendedPwd, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold)
                    Spacer(Modifier.height(8.dp))
                    OutlinedTextField(
                        value = pwdInput,
                        onValueChange = { pwdInput = it },
                        placeholder = { Text(if (st.hasUnattendedPassword) "••••••••" else s.passwordHint) },
                        visualTransformation = PasswordVisualTransformation(),
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    )
                    Spacer(Modifier.height(10.dp))
                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        Button(
                            onClick = {
                                if (pwdInput.isNotEmpty()) {
                                    vm.setUnattendedPassword(pwdInput)
                                    pwdInput = ""
                                }
                            },
                            enabled = pwdInput.isNotEmpty(),
                            shape = RoundedCornerShape(10.dp),
                        ) { Text(s.save) }
                        if (st.hasUnattendedPassword) {
                            OutlinedButton(
                                onClick = { vm.clearUnattendedPassword() },
                                shape = RoundedCornerShape(10.dp),
                            ) { Text(s.clear) }
                        }
                    }
                }
            }

            item { Spacer(Modifier.height(20.dp)) }
        }
    }
}

@Composable
private fun ToggleRow(label: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 4.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(label)
        Spacer(Modifier.width(12.dp))
        Switch(checked = checked, onCheckedChange = onChange)
    }
}
