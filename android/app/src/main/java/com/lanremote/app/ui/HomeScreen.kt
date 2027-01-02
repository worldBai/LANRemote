package com.lanremote.app.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.Devices
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.Key
import androidx.compose.material.icons.rounded.Link
import androidx.compose.material.icons.rounded.PhoneAndroid
import androidx.compose.material.icons.rounded.PowerSettingsNew
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Security
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.lanremote.app.R
import com.lanremote.app.ui.i18n.stringsFor
import com.lanremote.app.ui.theme.StatusAmber
import com.lanremote.app.ui.theme.StatusGreen
import com.lanremote.app.ui.theme.StatusRed

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun HomeScreen(
    state: AppUiState,
    vm: AppViewModel,
    onRequestStartHost: () -> Unit,
    onRequestStopHost: () -> Unit,
    onOpenAccessibilitySettings: () -> Unit,
) {
    val s = stringsFor(state.settings.language)

    Column(
        modifier = Modifier
            .fillMaxSize()
            .windowInsetsPadding(WindowInsets.safeDrawing),
    ) {
        TopAppBar(
            title = {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Image(
                        painter = painterResource(R.drawable.ic_brand_logo),
                        contentDescription = null,
                        modifier = Modifier.size(28.dp),
                    )
                    Spacer(Modifier.width(10.dp))
                    Text(s.appTitle, fontWeight = FontWeight.SemiBold)
                }
            },
            actions = {
                IconButton(onClick = { vm.navigateTo(AppScreen.SETTINGS) }) {
                    Icon(Icons.Rounded.Settings, contentDescription = s.settings)
                }
            },
            colors = TopAppBarDefaults.topAppBarColors(
                containerColor = MaterialTheme.colorScheme.background,
            ),
        )

        BoxWithConstraints(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = 16.dp),
        ) {
            val wide = maxWidth >= 600.dp
            if (wide) {
                Row(
                    modifier = Modifier.fillMaxSize(),
                    horizontalArrangement = Arrangement.spacedBy(16.dp),
                ) {
                    LazyColumn(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(14.dp),
                    ) {
                        item { QuickConnectCard(state, vm, s) }
                        item { HostControlCard(state.host, s, vm, onRequestStartHost, onRequestStopHost, onOpenAccessibilitySettings) }
                        item { Spacer(Modifier.height(16.dp)) }
                    }
                    LazyColumn(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(14.dp),
                    ) {
                        item { DiscoveredDevicesCard(state.discovered, vm, s) }
                        if (state.savedPeers.isNotEmpty()) {
                            item { SavedPeersCard(state.savedPeers, vm, s) }
                        }
                        item { Spacer(Modifier.height(16.dp)) }
                    }
                }
            } else {
                LazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    verticalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    item { QuickConnectCard(state, vm, s) }
                    item { DiscoveredDevicesCard(state.discovered, vm, s) }
                    if (state.savedPeers.isNotEmpty()) {
                        item { SavedPeersCard(state.savedPeers, vm, s) }
                    }
                    item { HostControlCard(state.host, s, vm, onRequestStartHost, onRequestStopHost, onOpenAccessibilitySettings) }
                    item { Spacer(Modifier.height(20.dp)) }
                }
            }
        }
    }

    state.connectDialog?.let { dlg ->
        ConnectDialog(dlg, s, vm)
    }
}

@Composable
private fun QuickConnectCard(
    state: AppUiState,
    vm: AppViewModel,
    s: com.lanremote.app.ui.i18n.UiStrings,
) {
    CardShell {
        Text(
            s.quickConnect,
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.SemiBold,
        )
        Spacer(Modifier.height(10.dp))
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            OutlinedTextField(
                value = state.manualEndpoint,
                onValueChange = { vm.setManualEndpoint(it) },
                modifier = Modifier.weight(1f),
                placeholder = { Text(s.endpointHint, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                singleLine = true,
                shape = RoundedCornerShape(12.dp),
            )
            Button(
                onClick = {
                    val ep = state.manualEndpoint.trim()
                    if (ep.isNotEmpty()) {
                        vm.openConnectDialog(ep, ep, "")
                    }
                },
                enabled = state.manualEndpoint.isNotBlank(),
                shape = RoundedCornerShape(12.dp),
                modifier = Modifier.height(52.dp),
            ) {
                Icon(Icons.Rounded.Link, contentDescription = null, modifier = Modifier.size(18.dp))
                Spacer(Modifier.width(6.dp))
                Text(s.connect)
            }
        }
    }
}

@Composable
private fun DiscoveredDevicesCard(
    devices: List<DiscoveredItem>,
    vm: AppViewModel,
    s: com.lanremote.app.ui.i18n.UiStrings,
) {
    CardShell {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                s.discoveredDevices,
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold,
            )
            IconButton(onClick = { vm.refreshDiscovered() }, modifier = Modifier.size(32.dp)) {
                Icon(Icons.Rounded.Refresh, contentDescription = s.refresh, modifier = Modifier.size(18.dp))
            }
        }
        Spacer(Modifier.height(8.dp))
        if (devices.isEmpty()) {
            Text(
                s.scanningHint,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(vertical = 8.dp),
            )
        } else {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                devices.forEach { d ->
                    DeviceRow(
                        name = d.name,
                        subtitle = "${d.endpoint} · ${d.os.uppercase()}" +
                            if (d.resolution.isNotEmpty()) " · ${d.resolution}" else "",
                        os = d.os,
                        badge = null,
                        onClick = { vm.openConnectDialog(d.name, d.endpoint, d.fingerprint) },
                    )
                }
            }
        }
    }
}

@Composable
private fun SavedPeersCard(
    peers: List<SavedPeerItem>,
    vm: AppViewModel,
    s: com.lanremote.app.ui.i18n.UiStrings,
) {
    var editingPeer by remember { mutableStateOf<SavedPeerItem?>(null) }

    CardShell {
        Text(
            s.savedPeers,
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.SemiBold,
        )
        Spacer(Modifier.height(8.dp))
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            peers.forEach { p ->
                val macSuffix = if (!p.macAddr.isNullOrBlank()) " · ${p.macAddr}" else ""
                DeviceRow(
                    name = p.name,
                    subtitle = "${p.endpoint} · ${p.os.uppercase()}$macSuffix",
                    os = p.os,
                    badge = if (p.hasSavedPassword) s.savedPwdBadge else null,
                    onClick = { vm.openConnectDialog(p.name, p.endpoint, p.fingerprint) },
                    onWake = if (!p.macAddr.isNullOrBlank()) {
                        { vm.wakeSavedPeer(p) }
                    } else {
                        null
                    },
                    wakeLabel = s.wakeHost,
                    onEditMac = { editingPeer = p },
                    editMacLabel = s.setMac,
                    onRemove = { vm.removeSavedPeer(p.endpoint) },
                )
            }
        }
    }

    editingPeer?.let { peer ->
        MacAddressDialog(
            peer = peer,
            s = s,
            onDismiss = { editingPeer = null },
            onSave = { mac, onResult -> vm.setSavedPeerMac(peer.endpoint, mac, onResult) },
        )
    }
}

@Composable
private fun MacAddressDialog(
    peer: SavedPeerItem,
    s: com.lanremote.app.ui.i18n.UiStrings,
    onDismiss: () -> Unit,
    onSave: (String, (Boolean) -> Unit) -> Unit,
) {
    var macInput by remember(peer.endpoint, peer.macAddr) {
        mutableStateOf(peer.macAddr.orEmpty())
    }
    var showError by remember(peer.endpoint) { mutableStateOf(false) }
    var saving by remember(peer.endpoint) { mutableStateOf(false) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = {
            Text(
                "${s.macDialogTitle} · ${peer.name}",
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    peer.endpoint,
                    style = MaterialTheme.typography.bodySmall,
                    fontFamily = FontFamily.Monospace,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                OutlinedTextField(
                    value = macInput,
                    onValueChange = {
                        macInput = it
                        showError = false
                    },
                    placeholder = { Text(s.macHint) },
                    singleLine = true,
                    isError = showError,
                    modifier = Modifier.fillMaxWidth(),
                )
                if (showError) {
                    Text(
                        s.invalidMac,
                        color = StatusRed,
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
            }
        },
        confirmButton = {
            Button(
                enabled = !saving,
                onClick = {
                    saving = true
                    onSave(macInput) { ok ->
                        saving = false
                        if (ok) {
                            onDismiss()
                        } else {
                            showError = true
                        }
                    }
                },
            ) {
                Text(s.save)
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text(s.cancel)
            }
        },
    )
}

@Composable
private fun DeviceRow(
    name: String,
    subtitle: String,
    os: String,
    badge: String?,
    onClick: () -> Unit,
    onWake: (() -> Unit)? = null,
    wakeLabel: String? = null,
    onEditMac: (() -> Unit)? = null,
    editMacLabel: String? = null,
    onRemove: (() -> Unit)? = null,
) {
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(12.dp),
        color = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.6f),
    ) {
        Row(
            modifier = Modifier.padding(12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(
                imageVector = when {
                    os.contains("android", true) -> Icons.Rounded.PhoneAndroid
                    os.contains("mac", true) || os.contains("linux", true) || os.contains("win", true) -> Icons.Rounded.Computer
                    else -> Icons.Rounded.Devices
                },
                contentDescription = null,
                tint = MaterialTheme.colorScheme.primary,
                modifier = Modifier.size(26.dp),
            )
            Column(modifier = Modifier.weight(1f)) {
                Text(name, fontWeight = FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(
                    subtitle,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (badge != null) {
                Surface(
                    shape = RoundedCornerShape(99.dp),
                    color = StatusGreen.copy(alpha = 0.16f),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Icon(Icons.Rounded.Key, contentDescription = null, tint = StatusGreen, modifier = Modifier.size(12.dp))
                        Spacer(Modifier.width(4.dp))
                        Text(badge, style = MaterialTheme.typography.labelSmall, color = StatusGreen)
                    }
                }
            }
            if (onWake != null) {
                IconButton(
                    onClick = onWake,
                    modifier = Modifier.size(32.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.PowerSettingsNew,
                        contentDescription = wakeLabel,
                        tint = StatusAmber,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
            if (onEditMac != null) {
                IconButton(
                    onClick = onEditMac,
                    modifier = Modifier.size(32.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Edit,
                        contentDescription = editMacLabel,
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.size(17.dp),
                    )
                }
            }
            if (onRemove != null) {
                IconButton(
                    onClick = onRemove,
                    modifier = Modifier.size(32.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Close,
                        contentDescription = null,
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
        }
    }
}

@Composable
private fun HostControlCard(
    host: HostState,
    s: com.lanremote.app.ui.i18n.UiStrings,
    vm: AppViewModel,
    onRequestStartHost: () -> Unit,
    onRequestStopHost: () -> Unit,
    onOpenAccessibilitySettings: () -> Unit,
) {
    CardShell {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Column {
                Text(
                    s.hostModeTitle,
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    if (host.running) s.hostRunning else s.hostStopped,
                    style = MaterialTheme.typography.bodySmall,
                    color = if (host.running) StatusGreen else MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            if (host.running) {
                Button(
                    onClick = onRequestStopHost,
                    colors = ButtonDefaults.buttonColors(containerColor = StatusRed),
                    shape = RoundedCornerShape(10.dp),
                ) {
                    Icon(Icons.Rounded.Stop, contentDescription = null, modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(4.dp))
                    Text(s.stopHost)
                }
            } else {
                Button(onClick = onRequestStartHost, shape = RoundedCornerShape(10.dp)) {
                    Text(s.startHost)
                }
            }
        }

        if (host.running) {
            Spacer(Modifier.height(12.dp))
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Column {
                    Text(s.pinLabel, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    Text(
                        host.pin.chunked(3).joinToString(" "),
                        style = MaterialTheme.typography.headlineSmall,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.Bold,
                    )
                }
                OutlinedButton(onClick = { vm.refreshPin() }, shape = RoundedCornerShape(10.dp)) {
                    Icon(Icons.Rounded.Refresh, contentDescription = null, modifier = Modifier.size(16.dp))
                    Spacer(Modifier.width(4.dp))
                    Text(s.refresh)
                }
            }
            if (host.ips.isNotEmpty()) {
                Spacer(Modifier.height(6.dp))
                Text(
                    host.ips.joinToString(" · ") { "$it:${host.port}" },
                    style = MaterialTheme.typography.bodySmall,
                    fontFamily = FontFamily.Monospace,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            host.connectedClient?.let { client ->
                Spacer(Modifier.height(4.dp))
                Text("已连接: $client", style = MaterialTheme.typography.bodySmall, color = StatusGreen)
            }
            if (host.privacyActive) {
                Spacer(Modifier.height(10.dp))
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(10.dp),
                    color = StatusAmber.copy(alpha = 0.16f),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 12.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Row(
                            modifier = Modifier.weight(1f),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Icon(
                                Icons.Rounded.Security,
                                contentDescription = null,
                                tint = StatusAmber,
                                modifier = Modifier.size(18.dp),
                            )
                            Spacer(Modifier.width(8.dp))
                            Text(
                                s.hostPrivacyActiveBanner,
                                style = MaterialTheme.typography.bodySmall,
                                color = StatusAmber,
                            )
                        }
                        Spacer(Modifier.width(8.dp))
                        TextButton(onClick = { vm.disableHostPrivacy() }) {
                            Text(s.disablePrivacy)
                        }
                    }
                }
            }
        }

        Spacer(Modifier.height(10.dp))
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                modifier = Modifier.weight(1f),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    Icons.Rounded.Security,
                    contentDescription = null,
                    tint = if (host.accessibilityEnabled) StatusGreen else StatusAmber,
                    modifier = Modifier.size(18.dp),
                )
                Spacer(Modifier.width(8.dp))
                Text(
                    if (host.accessibilityEnabled) s.a11yEnabled else s.a11yDisabled,
                    style = MaterialTheme.typography.bodySmall,
                    color = if (host.accessibilityEnabled) StatusGreen else StatusAmber,
                )
            }
            if (!host.accessibilityEnabled) {
                TextButton(onClick = onOpenAccessibilitySettings) {
                    Text(s.openA11y)
                }
            }
        }
    }
}

@Composable
private fun ConnectDialog(
    dlg: ConnectDialogState,
    s: com.lanremote.app.ui.i18n.UiStrings,
    vm: AppViewModel,
) {
    AlertDialog(
        onDismissRequest = { vm.cancelConnect() },
        title = { Text("${s.connect} · ${dlg.targetName}", maxLines = 1, overflow = TextOverflow.Ellipsis) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(
                    dlg.endpoint,
                    style = MaterialTheme.typography.bodySmall,
                    fontFamily = FontFamily.Monospace,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
                    SegmentedButton(
                        selected = dlg.authMode == "pin",
                        onClick = { vm.updateConnectDialog { it.copy(authMode = "pin", error = null) } },
                        shape = SegmentedButtonDefaults.itemShape(0, 2),
                    ) { Text(s.authPin) }
                    SegmentedButton(
                        selected = dlg.authMode == "password",
                        onClick = { vm.updateConnectDialog { it.copy(authMode = "password", error = null) } },
                        shape = SegmentedButtonDefaults.itemShape(1, 2),
                    ) { Text(s.authPassword) }
                }

                if (dlg.authMode == "pin") {
                    OutlinedTextField(
                        value = dlg.pinInput,
                        onValueChange = { v -> vm.updateConnectDialog { it.copy(pinInput = v, error = null) } },
                        label = { Text(s.pinHint) },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                } else {
                    OutlinedTextField(
                        value = dlg.passwordInput,
                        onValueChange = { v -> vm.updateConnectDialog { it.copy(passwordInput = v, error = null) } },
                        label = { Text(s.passwordHint) },
                        visualTransformation = PasswordVisualTransformation(),
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Checkbox(
                            checked = dlg.rememberPassword,
                            onCheckedChange = { c -> vm.updateConnectDialog { it.copy(rememberPassword = c) } },
                        )
                        Text(s.rememberPwd, style = MaterialTheme.typography.bodySmall)
                    }
                }

                dlg.error?.let { err ->
                    Text(err, color = StatusRed, style = MaterialTheme.typography.bodySmall)
                }
            }
        },
        confirmButton = {
            Button(
                onClick = { vm.submitConnect() },
                enabled = !dlg.connecting,
            ) {
                if (dlg.connecting) {
                    CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.width(6.dp))
                    Text(s.connecting)
                } else {
                    Text(s.connect)
                }
            }
        },
        dismissButton = {
            TextButton(onClick = { vm.cancelConnect() }) {
                Text(s.cancel)
            }
        },
    )
}

@Composable
internal fun CardShell(content: @Composable () -> Unit) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        color = MaterialTheme.colorScheme.surface,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline.copy(alpha = 0.6f)),
    ) {
        Column(modifier = Modifier.padding(16.dp)) {
            content()
        }
    }
}
