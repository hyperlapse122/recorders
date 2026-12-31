package dev.h82.recorders.example.platform

import android.annotation.SuppressLint
import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiNetworkSpecifier
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.delay
import uniffi.recorders_core.Hotspot
import uniffi.recorders_core.HotspotAccess
import uniffi.recorders_core.PlatformException

/**
 * Android scans once at the request, and then not again for up to 18 seconds.
 * A recorder needs this long to turn its network on, so ask only then.
 */
internal const val NETWORK_START_MS = 3_000L

/**
 * Joins a recorder's Wi-Fi network for this process only.
 *
 * Android asks the user the first time. Use one instance per process, because
 * the process can be bound to only one network.
 */
@SuppressLint("MissingPermission")
class AndroidHotspot(context: Context) : Hotspot {
    private val context = context.applicationContext
    private val manager = this.context.getSystemService(ConnectivityManager::class.java)
    private val lock = Any()
    private var active: Joining? = null

    override suspend fun join(access: HotspotAccess) = join(access.ssid(), access.password())

    override suspend fun leave() {
        val joining = synchronized(lock) { active } ?: return
        if (!release(joining)) throw PlatformException.Failed("Android did not restore the previous network")
    }

    internal suspend fun join(ssid: String, password: String): Unit = context.withPermissions(hotspotPermissions) {
        val request = request(ssid, password)
        val joining = synchronized(lock) {
            if (active != null) throw PlatformException.Failed("another recorder's network is in use")
            Joining(manager.boundNetworkForProcess).also { active = it }
        }
        try {
            delay(NETWORK_START_MS)
            manager.requestNetwork(request, joining)
            joining.joined.await()
        } catch (error: Throwable) {
            // Withdraws the request, and with it Android's question to the user.
            release(joining)
            throw error
        }
    }

    private fun request(ssid: String, password: String): NetworkRequest {
        val specifier = try {
            WifiNetworkSpecifier.Builder().setSsid(ssid)
                .apply { if (password.isNotEmpty()) setWpa2Passphrase(password) }
                .build()
        } catch (_: IllegalArgumentException) {
            throw PlatformException.Failed("the recorder sent invalid Wi-Fi credentials")
        }
        return NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            .setNetworkSpecifier(specifier)
            .build()
    }

    private inner class Joining(private val previous: Network?) : ConnectivityManager.NetworkCallback() {
        val joined = CompletableDeferred<Unit>()
        private var bound: Network? = null

        override fun onAvailable(network: Network) {
            synchronized(lock) {
                // It can come after `release`. Binding then would strand the process.
                if (active !== this || bound != null) return
                if (manager.bindProcessToNetwork(network)) {
                    bound = network
                    joined.complete(Unit)
                } else {
                    joined.completeExceptionally(PlatformException.Failed("Android did not route to the recorder"))
                }
            }
        }

        override fun onUnavailable() {
            joined.completeExceptionally(PlatformException.Failed("the recorder's network was declined or not found"))
        }

        override fun onLost(network: Network) {
            synchronized(lock) { if (bound == network) unbind() }
        }

        /** Returns whether the process is back on its previous network. */
        fun unbind(): Boolean {
            val left = bound ?: return true
            bound = null
            // Another part of the application may have bound the process since.
            val current = manager.boundNetworkForProcess
            if (current != null && current != left) return true
            if (manager.bindProcessToNetwork(previous)) return true
            manager.bindProcessToNetwork(null)
            return false
        }
    }

    private fun release(joining: Joining): Boolean {
        synchronized(lock) {
            if (active !== joining) return true
            active = null
            // Throws when the request was never made.
            ignoringErrors { manager.unregisterNetworkCallback(joining) }
            return joining.unbind()
        }
    }
}
