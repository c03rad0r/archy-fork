package com.archipelago.app.fips

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.VpnService
import android.os.Build
import android.os.ParcelFileDescriptor
import android.util.Log
import com.archipelago.app.MainActivity
import com.archipelago.app.R
import com.archipelago.app.data.ServerPreferences
import com.archipelago.app.network.probeTcpOrigin
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/**
 * VpnService hosting the embedded FIPS mesh node.
 *
 * Split tunnel: only fd00::/8 (the FIPS ULA space) routes into the TUN, so
 * normal phone traffic is untouched — this is mesh reachability, not a
 * default-route VPN. The service retains the interface; Rust owns a duplicate
 * descriptor for its packet pump so native links can restart without losing it.
 */
class ArchyVpnService : VpnService() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val meshStartMutex = Mutex()
    private val usbController by lazy { UsbMeshController(this) }
    private var warmerJob: Job? = null
    private var handoffKickJob: Job? = null
    // Keep the Android interface alive while replacing stale native links.
    // Rust receives an owned duplicate, never the service's retained handle.
    private var tunnel: ParcelFileDescriptor? = null
    private var activePeersJson: String? = null
    private var selectedUplinkBefore = false
    @Volatile private var shuttingDown = false

    // Track the real uplink and bind FIPS's UDP socket to it. Updating VPN
    // metadata alone does not move a native socket to the new network.
    private var connectivityManager: ConnectivityManager? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    @Volatile
    private var currentUnderlying: Network? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            shutdown()
            return START_NOT_STICKY
        }
        if (shuttingDown) return START_NOT_STICKY
        startForeground(NOTIFICATION_ID, buildNotification())
        scope.launch { meshStartMutex.withLock { startMesh() } }
        return START_STICKY
    }

    private suspend fun startMesh() {
        if (!FipsNative.available) {
            shutdown()
            return
        }
        val prefs = FipsPreferences(this)
        val identity = FipsManager.ensureIdentity(prefs)
        val peersJson = prefs.combinedPeersJson()
        if (identity == null || peersJson == "[]") {
            Log.w(TAG, "mesh not configured — stopping")
            shutdown()
            return
        }
        // Party mode: fixed inbound UDP bind so a nearby phone can dial us
        // directly over a shared LAN/hotspot (no internet required).
        val listenPort = if (prefs.partyListen()) PartyQr.PARTY_UDP_PORT else 0

        // A fresh app open re-triggers the service. Tearing a HEALTHY mesh
        // down to rebuild it costs ~8s of anchor+session bring-up on every
        // launch (observed live: stop 00:34:38 → session back 00:34:49) and
        // is what made "freshly loading the app" slow. Keep a running node;
        // restart only when it's dead or a pairing changed the peer set.
        if (FipsNative.isRunning() && !FipsManager.peersDirty) {
            Log.i(TAG, "mesh already running — keeping warm sessions")
            startSessionWarmer()
            registerNetworkHandoff()
            usbController.start(FipsNative.usbGeneration())
            return
        }
        val transportPeersJson = resolveUdpPeerAddresses(peersJson)
        FipsManager.peersDirty = false
        // Re-establishing while running would strand the old fd; restart clean.
        usbController.pause()
        if (FipsNative.isRunning()) FipsNative.stop()

        val pfd = try {
            Builder()
                .setSession("Archipelago Mesh")
                .setMtu(1280)
                .addAddress(identity.address, 128)
                .addRoute("fd00::", 8)
                // The TUN is IPv6-only. Android blocks every address family
                // the VPN has no address for — without this, bringing the
                // mesh up cut ALL of the phone's IPv4 internet.
                .allowFamily(android.system.OsConstants.AF_INET)
                // And let apps that bind their own network skip the TUN
                // entirely — this is mesh reachability, not a privacy VPN.
                .allowBypass()
                .apply {
                    // Android 10+ treats VPN networks as METERED by default,
                    // which flips the whole phone into data-saver behaviour
                    // (background sync off, "metered" warnings) while the
                    // mesh is up. It inherits the underlying network's real
                    // metered state instead.
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) setMetered(false)
                }
                .establish()
        } catch (e: Exception) {
            Log.e(TAG, "VPN establish failed", e)
            null
        }
        if (pfd == null) {
            shutdown()
            return
        }

        tunnel?.close()
        tunnel = pfd
        activePeersJson = transportPeersJson
        val fd = ParcelFileDescriptor.dup(pfd.fileDescriptor).detachFd()
        val result = FipsNative.start(identity.secret, transportPeersJson, fd, listenPort)
        if (shuttingDown) {
            FipsNative.stop()
            return
        }
        Log.i(TAG, "mesh start: $result (listen=$listenPort)")
        if (result.contains("\"error\"")) {
            shutdown()
        } else {
            usbController.start(FipsNative.usbGeneration())
            // A restart creates fresh sockets even if the Network is unchanged.
            currentUnderlying?.let { bindTransportSockets(it) }
            startSessionWarmer()
            registerNetworkHandoff()
            // Phone-to-phone chat/beam + the phone's own mesh-served page.
            FlareServer.start(this, identity.address, identity.npub, prefs.partyName())
            // Mutual pairing: when a phone that scanned OUR QR announces
            // itself, store it as a party peer and re-run the mesh config so
            // this side gets the peer + chat entry without scanning back.
            FlareServer.onHello = { peer ->
                scope.launch {
                    prefs.upsertPartyPeer(peer)
                    FipsManager.requestMeshRestart(this@ArchyVpnService)
                }
            }
        }
    }

    /**
     * Pre-warm + keep-warm mesh sessions to every known node ULA.
     *
     * Discovery + first session through the public tree can take 15s+
     * (from node diagnosis) — paying that cost here, the
     * moment the tunnel is up, means the connect probe and WebView hit an
     * established session instead of timing out on a cold one. The periodic
     * touch afterwards keeps the session from idling out. Failed connects
     * are expected and cheap; the attempt itself is what drives discovery.
     */
    private fun startSessionWarmer() {
        warmerJob?.cancel()
        warmerJob = scope.launch {
            val prefs = ServerPreferences(this@ArchyVpnService)
            val fipsPrefs = FipsPreferences(this@ArchyVpnService)
            var round = 0
            while (isActive && FipsNative.isRunning()) {
                val targets = try {
                    prefs.savedServers.first()
                        .mapNotNull { it.meshIp.ifBlank { null } }
                        .map { it to 80 } +
                        // Party phones answer on the flare port, not :80.
                        fipsPrefs.partyPeers().map { it.ula to PartyQr.FLARE_PORT }
                } catch (_: Exception) {
                    emptyList()
                }.distinct()
                if (round == 0) Log.i(TAG, "session warmer: ${targets.map { it.first }}")
                // Probe all targets CONCURRENTLY with a short timeout — the
                // old sequential 20s-per-target loop let one cold node starve
                // every other target for the whole aggressive window.
                targets.map { (ula, port) ->
                    launch {
                        // A handoff cancels this warmer. Close the old socket
                        // immediately instead of leaving its connect blocked
                        // on the vanished path until the five-second timeout.
                        // A failed probe still drives session discovery.
                        probeTcpOrigin("http://[${ula.removeSurrounding("[", "]")}]:$port", 5_000)
                    }
                }.forEach { it.join() }
                round++
                // Aggressive for the first ~minute (session bring-up), then a
                // slow keep-warm tick that costs nearly nothing.
                delay(if (round < 12) 5_000 else 60_000)
            }
        }
    }

    /**
     * Track the phone's default network and hand the mesh over to it as the
     * phone roams (Wi-Fi ⇄ 5G). Two actions per change:
     *  1. setUnderlyingNetworks(new) — the tunnel's packets follow the live
     *     network instead of dying on the one it launched with.
     *  2. re-home the mesh — bind UDP to the selected uplink, then replace
     *     stale links after a short debounce while keeping the TUN alive.
     *     Warmers establish sessions on the new path.
     * onAvailable also fires for the FIRST network, which is how the initial
     * underlying network gets set.
     *
     * requestNetwork, NOT registerDefaultNetworkCallback: this app is routed
     * through its own TUN, so its "default network" IS the VPN — a default
     * callback fires once with our own tunnel and never again on Wi-Fi ⇄ 5G.
     * A NetworkRequest's default capabilities include NOT_VPN, so requestNetwork
     * tracks the best real transport underneath instead.
     */
    private fun registerNetworkHandoff() {
        if (networkCallback != null) return
        val cm = getSystemService(ConnectivityManager::class.java) ?: return
        connectivityManager = cm
        val request = NetworkRequest.Builder()
            .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .build()
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                handoffTo(network)
            }

            override fun onLost(network: Network) {
                // The lost network was our underlying one — clear the pin so
                // the system falls back to whatever default remains; the next
                // onAvailable re-pins explicitly.
                if (network == currentUnderlying) {
                    currentUnderlying = null
                    runCatching { setUnderlyingNetworks(null) }
                }
            }
        }
        networkCallback = cb
        runCatching { cm.requestNetwork(request, cb) }.onFailure {
            networkCallback = null
            Log.e(TAG, "Could not register mesh uplink monitoring", it)
        }
    }

    private fun handoffTo(network: Network) {
        val changed = network != currentUnderlying
        val replaceStaleLinks = changed && selectedUplinkBefore
        selectedUplinkBefore = true
        currentUnderlying = network
        // Always re-assert; cheap and covers capability changes on the same
        // Network object.
        runCatching { setUnderlyingNetworks(arrayOf(network)) }
        bindTransportSockets(network)
        if (changed && FipsNative.isRunning()) {
            Log.i(TAG, "network handoff → re-homing mesh on new default network")
            // Rebinding UDP alone leaves the old LAN parent selected until
            // its 30-second dead-link timeout. On a confirmed uplink change,
            // replace those links while retaining the TUN, identity and URL.
            // Coalesce flaps, and never restart for the initial callback.
            handoffKickJob?.cancel()
            handoffKickJob = scope.launch {
                delay(500)
                meshStartMutex.withLock {
                    if (shuttingDown || currentUnderlying != network) return@withLock
                    if (replaceStaleLinks) {
                        runCatching { restartLinksOnUplink(network) }.onFailure {
                            if (it is CancellationException) throw it
                            if (!shuttingDown) {
                                Log.e(TAG, "Mesh uplink recovery failed", it)
                                shutdown()
                            }
                        }
                    }
                    if (FipsNative.isRunning()) startSessionWarmer()
                }
            }
        }
    }

    private suspend fun restartLinksOnUplink(network: Network) {
        val pfd = tunnel ?: return
        val peers = activePeersJson ?: return
        val prefs = FipsPreferences(this)
        val identity = FipsManager.ensureIdentity(prefs) ?: return
        val listenPort = if (prefs.partyListen()) PartyQr.PARTY_UDP_PORT else 0
        warmerJob?.cancel()
        currentCoroutineContext().ensureActive()
        if (shuttingDown || currentUnderlying != network) return
        val started = android.os.SystemClock.elapsedRealtime()
        usbController.pause()
        val fd = ParcelFileDescriptor.dup(pfd.fileDescriptor).detachFd()
        val result = FipsNative.start(identity.secret, peers, fd, listenPort)
        if (shuttingDown) {
            FipsNative.stop()
            return
        }
        if (result.contains("\"error\"")) {
            Log.e(TAG, "Could not restart mesh links after uplink change: $result")
            shutdown()
            return
        }
        currentUnderlying?.let { bindTransportSockets(it) }
        usbController.start(FipsNative.usbGeneration())
        Log.i(TAG, "mesh links restarted in ${android.os.SystemClock.elapsedRealtime() - started}ms; uplink current=${currentUnderlying == network}")
    }

    private fun bindTransportSockets(network: Network) {
        if (!FipsNative.available) return
        // Native duplicates under its lifecycle lock; no borrowed descriptor
        // can be closed/reused while this pass sets options. Closing the
        // duplicate leaves the native socket (and its network binding) intact.
        for (fd in FipsNative.duplicateUdpSockets()) {
            runCatching {
                ParcelFileDescriptor.adoptFd(fd).use { socket ->
                    check(protect(socket.fd)) { "Could not protect FIPS UDP socket" }
                    network.bindSocket(socket.fileDescriptor)
                }
            }.onFailure { Log.w(TAG, "Could not bind FIPS UDP to uplink", it) }
        }
    }

    private fun unregisterNetworkHandoff() {
        handoffKickJob?.cancel()
        handoffKickJob = null
        val cm = connectivityManager
        val cb = networkCallback
        if (cm != null && cb != null) {
            runCatching { cm.unregisterNetworkCallback(cb) }
        }
        networkCallback = null
        connectivityManager = null
        currentUnderlying = null
        selectedUplinkBefore = false
    }

    private fun shutdown() {
        shuttingDown = true
        usbController.close()
        warmerJob?.cancel()
        unregisterNetworkHandoff()
        FlareServer.stop()
        FipsNative.stop()
        tunnel?.close()
        tunnel = null
        activePeersJson = null
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        shuttingDown = true
        usbController.close()
        unregisterNetworkHandoff()
        FipsNative.stop()
        tunnel?.close()
        tunnel = null
        activePeersJson = null
        scope.cancel()
        super.onDestroy()
    }

    override fun onRevoke() {
        // User pulled VPN permission from system settings.
        shutdown()
    }

    private fun buildNotification(): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            manager.createNotificationChannel(
                NotificationChannel(
                    CHANNEL_ID,
                    "Mesh connection",
                    NotificationManager.IMPORTANCE_MIN,
                ).apply { description = "Keeps the node reachable from anywhere" }
            )
        }
        val tapIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(this, CHANNEL_ID)
            .setContentTitle("Connected to your Archipelago")
            .setContentText("Secure mesh link active")
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentIntent(tapIntent)
            .setOngoing(true)
            .build()
    }

    companion object {
        const val ACTION_STOP = "com.archipelago.app.fips.STOP"
        private const val CHANNEL_ID = "archy_mesh"
        private const val NOTIFICATION_ID = 4841
        private const val TAG = "ArchyVpnService"
    }
}
