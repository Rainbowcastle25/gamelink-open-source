package io.gamelink.app

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONObject

data class BridgeView(val phase: String = "idle", val message: String = "Stopped",
                      val phone: Boolean = false, val localPort: Int = 0, val gameReachable: String = "unknown",
                      val sessions: Int = 0, val address: String = "",
                      val path: String = "unknown", val stage: String = "stopped", val serverId: String? = null)

/** Foreground service is the sole runtime owner. It survives activity closure;
 * process death is fail-closed and requires another explicit user start.
 * All reducer events/effects run on Main. Blocking Go operations run on IO. */
class BridgeService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var state = JSONObject().put("phase", "idle").put("generation", 0)
    private var runtime: mobile.Runtime? = null
    private var runtimeGeneration = -1L
    private var poll: Job? = null
    private var phoneLink: PhoneLink? = null
    private var network: WifiNetwork? = null
    private var watcher: WifiNetworks? = null
    private var wake: PowerManager.WakeLock? = null
    private var multicast: WifiManager.MulticastLock? = null
    private var wifi: WifiManager.WifiLock? = null
    private var stopping = false
    private var destroying = false
    private var finalView = BridgeView()

    override fun onCreate() {
        super.onCreate()
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, "GameLink connections", NotificationManager.IMPORTANCE_LOW))
        watcher = WifiNetworks(this) { networks -> scope.launch {
            if (!stopping && phoneLink != null && phoneLink != watcher?.phoneLink()) {
                stopping = true
                reduce(JSONObject().put("type", "stop"))
                finalView = BridgeView("error", "Network changed. Start phone play again.")
                stopSelf()
                return@launch
            }
            val selected = network ?: return@launch
            if (!stopping && selected !in networks) {
                stopping = true
                reduce(JSONObject().put("type", "network_lost").put("generation", state.getLong("generation")))
                stopSelf()
            }
        } }.also { it.start() }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == STOP) {
            if (stopping) return START_NOT_STICKY
            stopping = true
            scope.launch { reduce(JSONObject().put("type", "stop")); stopSelf() }
            return START_NOT_STICKY
        }
        // Promote before any IO, including on duplicate start requests.
        val phone = intent?.getBooleanExtra("phone", false) == true
        val running = network != null || phoneLink != null
        val message = if (running) mutableView.value.message else if (phone) "Starting phone play" else "Starting console bridge"
        if (Build.VERSION.SDK_INT >= 29) startForeground(NOTIFICATION, notification(message),
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        else startForeground(NOTIFICATION, notification(message))
        if (stopping || running) return START_NOT_STICKY
        val id = intent?.getStringExtra("serverId")
        val handle = intent?.getStringExtra("networkId")
        if (id == null || (!phone && (handle == null ||
            (Build.VERSION.SDK_INT >= 37 && checkSelfPermission(Manifest.permission.ACCESS_LOCAL_NETWORK) != PackageManager.PERMISSION_GRANTED)))) {
            finalView = BridgeView("error", "Grant local network access and start the bridge from GameLink.")
            stopSelf()
            return START_NOT_STICKY
        }
        scope.launch {
            try {
                val event = if (phone) {
                    phoneLink = requireNotNull(watcher?.phoneLink())
                    JSONObject().put("type", "start_phone")
                } else {
                    val selected = requireNotNull(watcher?.activeWifi())
                    require(selected.id == handle)
                    network = selected
                    JSONObject().put("type", "start").put("localIpv4", selected.address)
                }
                mutableView.value = BridgeView("connecting", message, phone = phone,
                    address = network?.address.orEmpty(), serverId = id)
                val server = withContext(Dispatchers.IO) { Repository.get(this@BridgeService).servers().first { it.id == id } }
                if (stopping) return@launch
                reduce(event.put("server", server.metadata()))
                if (state.getString("phase") == "error") stopSelf()
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                finalView = BridgeView("error", if (phone) "Cannot start. Check your internet connection and invitation."
                    else "Cannot start. Check storage, invitation, and the selected Wi-Fi network.")
                stopSelf()
            }
        }
        return START_NOT_STICKY
    }

    private suspend fun reduce(event: JSONObject) {
        val result = Core.reduce(state, event)
        state = result.getJSONObject("state")
        val effects = result.getJSONArray("effects")
        for (i in 0 until effects.length()) {
            val e = effects.getJSONObject(i)
            when (e.getString("type")) {
                "stop_transport" -> stopRuntime(e.getLong("generation"))
                "start_transport" -> startRuntime(e)
            }
        }
        publish()
    }

    private suspend fun startRuntime(effect: JSONObject) {
        val generation = effect.getLong("generation")
        val id = effect.getString("server_id")
        val phone = effect.isNull("local_ipv4")
        try {
            if (!phone) acquireLocks()
            val credentials = withContext(Dispatchers.IO) {
                val repo = Repository.get(this@BridgeService)
                repo.invitation(id) to repo.privateKey()
            }
            // Start validates and returns before any network work. Create and
            // retain the handle on Main, with no cancellable suspension between
            // the allocation and assignment (which could orphan a Go runtime).
            val created = try {
                if (stopping || destroying || state.getLong("generation") != generation) return
                if (phone) {
                    val config = GoTransport.phoneConfig(credentials.first, requireNotNull(phoneLink))
                    mobile.Mobile.start(config.toString(), credentials.second)
                } else {
                    val selected = requireNotNull(network)
                    val address = effect.getString("local_ipv4")
                    // Console discovery must stay bound to the selected Wi-Fi.
                    val index = java.net.NetworkInterface.getByInetAddress(java.net.InetAddress.getByName(address))
                        ?.index?.takeIf { it > 0 } ?: error("Wi-Fi interface unavailable")
                    GoTransport.start(credentials.first, address, selected.prefix, index, credentials.second)
                }
            } finally { credentials.second.fill(0) }
            runtime = created
            runtimeGeneration = generation
            poll = scope.launch {
                var lastStatus = ""
                var lockRenewed = android.os.SystemClock.elapsedRealtime()
                while (isActive && runtime === created) {
                    val s = withContext(Dispatchers.IO) { JSONObject(created.status()) }
                    val status = s.getString("state")
                    val health = s.optString("gameReachable", "unknown")
                    val healthChanged = health != mutableView.value.gameReachable
                    mutableView.value = mutableView.value.copy(sessions = s.optInt("sessions"),
                        localPort = s.optInt("localPort"), gameReachable = health,
                        path = s.optString("path", "unknown"), stage = s.optString("stage", "connecting"))
                    if (status != lastStatus || healthChanged) {
                        lastStatus = status
                        if (status == "error" || status == "stopped") {
                            reduce(JSONObject().put("type", "error").put("generation", generation)
                                .put("code", s.optString("code", "transport_failed")))
                            stopSelf()
                            break
                        }
                        reduce(JSONObject().put("type", "transport_status").put("generation", generation).put("status", status))
                    }
                    if (android.os.SystemClock.elapsedRealtime() - lockRenewed > 10 * 60 * 1000) {
                        wake?.acquire(15 * 60 * 1000L)
                        lockRenewed = android.os.SystemClock.elapsedRealtime()
                    }
                    delay(if (status == "connected") 5000 else 1000)
                }
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            releaseLocks()
            reduce(JSONObject().put("type", "error").put("generation", generation).put("code", "transport_failed"))
            stopSelf()
        }
    }

    private suspend fun stopRuntime(generation: Long) {
        if (runtimeGeneration != generation && runtime != null) return
        val currentPoll = poll
        poll = null
        // A terminal event may come from the polling job itself.
        if (currentPoll != currentCoroutineContext()[Job]) currentPoll?.cancel()
        val old = runtime
        runtime = null
        runtimeGeneration = -1
        if (old != null) withContext(Dispatchers.IO) { old.stop() }
        releaseLocks()
    }

    private fun publish() {
        val phase = state.getString("phase")
        val current = mutableView.value
        val message = when {
            phase == "connected" && current.phone && current.gameReachable == "no" ->
                "Host connected. Bedrock server unavailable. Check BDS and the host agent."
            phase == "connected" && current.phone && current.gameReachable != "yes" ->
                "Host connected. Bedrock status unknown."
            else -> state.optString("message").takeUnless { it == "null" || it.isBlank() } ?: "Stopped"
        }
        // Keep Start disabled until Android has retired this service instance.
        if (runtime == null) {
            finalView = BridgeView(phase, message)
            return
        }
        mutableView.value = current.copy(phase = phase, message = message)
        if (!destroying) getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification(message))
    }

    @Suppress("DEPRECATION") private fun acquireLocks() {
        if (wake != null) return
        wake = getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK,
            "GameLink:console-bridge").apply { setReferenceCounted(false); acquire(15 * 60 * 1000L) }
        val manager = applicationContext.getSystemService(WifiManager::class.java)
        multicast = manager.createMulticastLock("GameLink:discovery").apply { setReferenceCounted(false); acquire() }
        wifi = manager.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "GameLink:bridge")
            .apply { setReferenceCounted(false); acquire() }
    }
    private fun releaseLocks() {
        wake?.let { if (it.isHeld) it.release() }; wake = null
        multicast?.let { if (it.isHeld) it.release() }; multicast = null
        wifi?.let { if (it.isHeld) it.release() }; wifi = null
    }

    private fun notification(message: String): Notification {
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val stop = PendingIntent.getService(this, 1, Intent(this, BridgeService::class.java).setAction(STOP), PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, CHANNEL).setSmallIcon(android.R.drawable.stat_sys_upload_done)
            .setContentTitle("GameLink").setContentText(message).setContentIntent(open)
            .setOngoing(true).setCategory(Notification.CATEGORY_SERVICE)
            .addAction(Notification.Action.Builder(null, "Stop", stop).build()).build()
    }
    override fun onBind(intent: Intent?): IBinder? = null
    override fun onDestroy() {
        destroying = true
        watcher?.close()
        watcher = null
        // Go Stop is synchronous and bounded. Teardown survives cancellation of
        // the service's main scope. No new startup can publish after this flag.
        val old = runtime
        runtime = null
        scope.cancel()
        if (old != null) CoroutineScope(Dispatchers.IO).launch { old.stop() }
        releaseLocks()
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
        mutableView.value = finalView
    }
    companion object {
        const val STOP = "io.gamelink.app.STOP"
        private const val CHANNEL = "console-bridge"
        private const val NOTIFICATION = 100
        private val mutableView = MutableStateFlow(BridgeView())
        val view = mutableView.asStateFlow()
    }
}
