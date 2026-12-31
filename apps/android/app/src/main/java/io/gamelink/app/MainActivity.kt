package io.gamelink.app

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent { MaterialTheme { ConsoleBridge() } }
    }

    @Composable private fun ConsoleBridge() {
        val scope = rememberCoroutineScope()
        val scroll = rememberScrollState()
        val bridge by BridgeService.view.collectAsStateWithLifecycle()
        var servers by remember { mutableStateOf(emptyList<SavedServer>()) }
        var selectedId by remember { mutableStateOf("") }
        var publicKey by remember { mutableStateOf("") }
        var invitation by remember { mutableStateOf("") }
        var error by remember { mutableStateOf("") }
        var startError by remember { mutableStateOf("") }
        var removeError by remember { mutableStateOf("") }
        var busy by remember { mutableStateOf(false) }
        var wifi by remember { mutableStateOf(emptyList<WifiNetwork>()) }
        var networkId by remember { mutableStateOf("") }
        var consent by remember(networkId, selectedId) { mutableStateOf(false) }
        var showPrivacy by remember { mutableStateOf(false) }
        var permissionsVersion by remember { mutableIntStateOf(0) }
        val active = bridge.phase in listOf("connecting", "connected", "reconnecting", "unreachable") && bridge.address.isNotEmpty() || bridge.phase == "connecting"
        val permissions = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
            permissionsVersion++
        }
        fun requiredPermissions(): Array<String> = buildList {
            if (Build.VERSION.SDK_INT >= 33) add(Manifest.permission.POST_NOTIFICATIONS)
            if (Build.VERSION.SDK_INT >= 37) add(Manifest.permission.ACCESS_LOCAL_NETWORK)
        }.filter { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }.toTypedArray()
        LifecycleResumeEffect(Unit) {
            permissionsVersion++
            onPauseOrDispose { }
        }
        val missing = remember(permissionsVersion) { requiredPermissions() }
        val needsLan = Build.VERSION.SDK_INT >= 37 && Manifest.permission.ACCESS_LOCAL_NETWORK in missing
        val compatible = servers.any { it.id == selectedId && it.supportsBridge }

        LaunchedEffect(Unit) {
            try {
                val repo = Repository.get(this@MainActivity)
                val result = withContext(Dispatchers.IO) { repo.publicKey() to repo.servers() }
                publicKey = result.first; servers = result.second
                selectedId = bridge.serverId ?: servers.firstOrNull { it.supportsBridge }?.id ?: ""
            } catch (_: Exception) {
                error = "Cannot unlock device storage. Reinstalling creates a new identity that needs host approval."
            }
        }
        DisposableEffect(Unit) {
            val watcher = WifiNetworks(this@MainActivity) { networks -> runOnUiThread {
                wifi = networks
                if (networks.none { it.id == networkId }) networkId = networks.firstOrNull()?.id ?: ""
            } }
            watcher.start()
            onDispose { watcher.close() }
        }
        if (showPrivacy) {
            val policy = remember { assets.open("PRIVACY.md").bufferedReader().use { it.readText() } }
            AlertDialog(onDismissRequest = { showPrivacy = false },
                title = { Text("GameLink Android privacy policy") },
                text = { Text(policy.substringAfter("\n").trim().replace("## ", ""),
                    Modifier.verticalScroll(rememberScrollState())) },
                confirmButton = { TextButton(onClick = { showPrivacy = false }) { Text("Close") } })
        }
        Surface(Modifier.fillMaxSize()) {
            Column(Modifier.safeDrawingPadding().verticalScroll(scroll).padding(24.dp),
                verticalArrangement = Arrangement.spacedBy(16.dp)) {
                Text("GameLink", style = MaterialTheme.typography.headlineLarge)
                Text("Bedrock Console Bridge · Beta", style = MaterialTheme.typography.titleLarge)
                Text("Test a friend’s Minecraft Bedrock server on Xbox or PlayStation. Keep this phone on the console’s Wi-Fi. Console gameplay is unverified.")
                TextButton(onClick = { showPrivacy = true }) { Text("Privacy policy") }
                Card(Modifier.fillMaxWidth()) { Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(bridge.phase.replaceFirstChar { it.uppercase() }, style = MaterialTheme.typography.titleMedium)
                    Text(bridge.message)
                    if (bridge.address.isNotEmpty()) Text("Wi-Fi: ${bridge.address} · Sessions: ${bridge.sessions}")
                    if (active) Button(onClick = {
                        startService(Intent(this@MainActivity, BridgeService::class.java).setAction(BridgeService.STOP))
                    }) { Text("Stop bridge") }
                } }
                if (error.isNotBlank() && publicKey.isEmpty()) Text(error, color = MaterialTheme.colorScheme.error)
                Text("1. Approve this phone", style = MaterialTheme.typography.titleMedium)
                Text("Send your public key to the host. Ask them to approve this phone and send a private Console Bridge v1 invitation from their Linux agent.")
                if (publicKey.isNotEmpty()) {
                    Text(publicKey, style = MaterialTheme.typography.bodySmall)
                    OutlinedButton(onClick = {
                        getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("GameLink public key", publicKey))
                    }) { Text("Copy public key") }
                }
                Text("2. Import the host’s invitation", style = MaterialTheme.typography.titleMedium)
                OutlinedTextField(value = invitation, onValueChange = { if (it.length <= 8192) invitation = it },
                    label = { Text("Private GameLink invitation") }, modifier = Modifier.fillMaxWidth(),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                    visualTransformation = PasswordVisualTransformation(), singleLine = true,
                    enabled = !busy && !active)
                if (error.isNotBlank() && publicKey.isNotEmpty()) Text(error, color = MaterialTheme.colorScheme.error)
                Button(enabled = invitation.isNotBlank() && publicKey.isNotEmpty() && !busy && !active, onClick = {
                    busy = true; error = ""
                    scope.launch {
                        try {
                            val imported = withContext(Dispatchers.IO) { Repository.get(this@MainActivity).import(invitation.trim()) }
                            servers = withContext(Dispatchers.IO) { Repository.get(this@MainActivity).servers() }
                            selectedId = imported.id; invitation = ""
                        } catch (_: Exception) { error = "Invalid or unsupported invitation. Ask the host for a fresh invitation from an agent with Console Bridge enabled." }
                        finally { busy = false }
                    }
                }) { Text(if (busy) "Importing…" else "Import invitation") }
                Text("3. Select a server and Wi-Fi", style = MaterialTheme.typography.titleMedium)
                servers.forEach { server ->
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        RadioButton(selected = selectedId == server.id, enabled = !active && server.supportsBridge,
                            onClick = { selectedId = server.id })
                        Column(Modifier.weight(1f)) {
                            Text(server.name)
                            Text(if (server.supportsBridge) "Console Bridge v1" else "Ask for a Console Bridge v1 invitation",
                                style = MaterialTheme.typography.bodySmall)
                        }
                        TextButton(enabled = !active && !busy, onClick = {
                            busy = true; removeError = ""
                            scope.launch {
                                try {
                                    servers = withContext(Dispatchers.IO) {
                                        Repository.get(this@MainActivity).apply { remove(server.id) }.servers()
                                    }
                                    if (selectedId == server.id) selectedId = servers.firstOrNull { it.supportsBridge }?.id ?: ""
                                } catch (_: Exception) { removeError = "Cannot update device storage." }
                                finally { busy = false }
                            }
                        }) { Text("Remove") }
                    }
                }
                if (removeError.isNotBlank()) Text(removeError, color = MaterialTheme.colorScheme.error)
                if (wifi.isEmpty()) Text("Connect to a home Wi-Fi network with a private IPv4 address. It must be Android’s active network.")
                wifi.forEach { n -> Row {
                    RadioButton(selected = networkId == n.id, enabled = !active, onClick = { networkId = n.id })
                    Text(n.label, Modifier.padding(top = 12.dp))
                } }
                Row {
                    Checkbox(checked = consent || active, enabled = !active && compatible && networkId.isNotEmpty(), onCheckedChange = { consent = it })
                    Text("I trust this Wi-Fi. Let devices here discover the world and use this phone’s approval while the bridge runs. Minecraft’s own access rules still apply.", Modifier.padding(top = 8.dp))
                }
                if (missing.isNotEmpty()) {
                    Text(if (needsLan) "Allow local network access for console discovery. If denied, open GameLink’s permissions in Android Settings."
                        else "Allow notifications to stop the bridge from outside GameLink.")
                    OutlinedButton(onClick = { permissions.launch(missing) }) {
                        Text(if (needsLan) "Review permissions" else "Allow notifications")
                    }
                }
                if (startError.isNotBlank()) Text(startError, color = MaterialTheme.colorScheme.error)
                Button(modifier = Modifier.fillMaxWidth(), enabled = !active && !busy && consent && !needsLan &&
                    publicKey.isNotEmpty() && compatible && networkId.isNotEmpty(), onClick = {
                    startError = ""
                    try {
                        startForegroundService(Intent(this@MainActivity, BridgeService::class.java)
                            .putExtra("serverId", selectedId).putExtra("networkId", networkId))
                        scope.launch { scroll.animateScrollTo(0) }
                    } catch (_: Exception) { startError = "Android could not start the foreground service. Check permissions and try again." }
                }) { Text("Start console bridge") }
                Text("Once connected, open Minecraft on the console. Go to Play → Friends / LAN games and choose the world. Stop the bridge when you finish.")
                Text("Diagnostics", style = MaterialTheme.typography.titleMedium)
                Text("State: ${bridge.phase}\nConnection stage: ${bridge.stage}\nPath: ${bridge.path}\nActive sessions: ${bridge.sessions}\nStorage: Android Keystore, backup disabled\nConsole and screen-off gameplay: unverified",
                    style = MaterialTheme.typography.bodySmall)
                OutlinedButton(onClick = {
                    val diagnostic = "GameLink Android ${BuildConfig.VERSION_NAME}\nAndroid API ${Build.VERSION.SDK_INT}\nState: ${bridge.phase}\nStage: ${bridge.stage}\nPath: ${bridge.path}\nSessions: ${bridge.sessions}\nWi-Fi available: ${wifi.isNotEmpty()}\nConsole/screen-off validation: unverified"
                    getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("GameLink diagnostics", diagnostic))
                }) { Text("Copy safe diagnostics") }
            }
        }
    }
}
