package dev.streetlight.android

import android.content.Context
import android.net.ConnectivityManager
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.roundToInt
import java.io.File
import java.net.Inet4Address
import java.net.Inet6Address

internal data class SavedHost(
    val fingerprint: String,
    val name: String,
    val endpoint: String,
    val alias: String?,
    val preferred: String?,
    /** It has said how to wake it (REACH-1). */
    val wakes: Boolean = false,
) {
    val label get() = alias ?: name
    val route get() = preferred ?: endpoint
}

internal object HostProfiles {
    suspend fun load(directory: File): List<SavedHost> = withContext(Dispatchers.IO) {
        val data = JSONArray(RustBindings.profiles(directory.absolutePath))
        List(data.length()) { index ->
            val entry = data.getJSONObject(index)
            SavedHost(entry.getString("fingerprint"), entry.getString("name"), entry.getString("last_addr"),
                entry.optString("display_name").takeUnless { entry.isNull("display_name") || it.isBlank() },
                entry.optString("preferred_addr").takeUnless { entry.isNull("preferred_addr") || it.isBlank() },
                (entry.optJSONArray("wake_targets")?.length() ?: 0) > 0)
        }
    }

    suspend fun edit(directory: File, host: SavedHost, alias: String, endpoint: String): Boolean = withContext(Dispatchers.IO) {
        RustBindings.editProfile(directory.absolutePath, host.fingerprint, alias.trim(),
            endpoint.trim().let { if (it.isEmpty()) it else Endpoint.parse(it) })
    }

    /** Wakes [host]; the name of the other computer that sent the packet, if one did. */
    suspend fun wake(directory: File, host: SavedHost, name: String): String? = withContext(Dispatchers.IO) {
        RustBindings.wakeProfile(directory.absolutePath, host.fingerprint, name).ifEmpty { null }
    }

    /** Measures the network to [host], and says in words what it takes (REACH-4). */
    suspend fun testNetwork(directory: File, host: SavedHost, name: String): String = withContext(Dispatchers.IO) {
        val test = JSONObject(RustBindings.testNetwork(directory.absolutePath, host.fingerprint, name))
        val most = if (test.getBoolean("at_least")) "at least " else "about "
        "$most${test.getInt("kbps") / 1000} Mbit/s, ${"%.1f".format(test.getDouble("loss_percent"))} % lost, " +
            "${test.getDouble("rtt_ms").roundToInt()} ms${if (test.getBoolean("vpn")) ", through a VPN" else ""}. " +
            test.getJSONObject("advice").getString("text")
    }

    suspend fun forget(directory: File, host: SavedHost): Boolean = withContext(Dispatchers.IO) {
        RustBindings.forgetProfile(directory.absolutePath, host.fingerprint)
    }
}

internal data class LanHost(val label: String, val address: String)

/**
 * Short, explicit foreground browse. DNS-SD endpoints are hints, not trusted
 * device IDs. Rust proves the pinned fingerprint when opening a connection.
 */
internal class HostDiscovery(private val app: Context) {
    private val manager = app.getSystemService(NsdManager::class.java)
    private val main = Handler(Looper.getMainLooper())
    private var current: Browse? = null
    // Older Android versions accept only one resolve at a time across scans.
    private var resolving: NsdManager.ResolveListener? = null
    private var timeout: Runnable? = null

    fun scan(results: (List<LanHost>, String?, Boolean) -> Unit) {
        stop()
        val nsd = manager ?: run { results(emptyList(), "LAN discovery is unavailable.", false); return }
        val attempt = Browse(results)
        current = attempt
        attempt.publish(true)
        try {
            if (Build.VERSION.SDK_INT <= 32) {
                val wifi = app.applicationContext.getSystemService(WifiManager::class.java)
                attempt.lock = wifi?.createMulticastLock("Streetlight LAN scan")?.apply { setReferenceCounted(false); acquire() }
            }
            nsd.discoverServices(TYPE, NsdManager.PROTOCOL_DNS_SD, attempt)
            timeout = Runnable {
                if (current === attempt) {
                    attempt.publish(false)
                    stop()
                }
            }.also { main.postDelayed(it, 4500) }
        } catch (failure: SecurityException) {
            attempt.publish(false, "Android denied local network access. Check this app's permissions.")
            stop()
        } catch (failure: IllegalArgumentException) {
            attempt.publish(false, "Could not start LAN discovery.")
            stop()
        }
    }

    fun stop() {
        val attempt = current ?: return
        current = null
        timeout?.let(main::removeCallbacks)
        timeout = null
        try { manager?.stopServiceDiscovery(attempt) } catch (_: IllegalArgumentException) { }
        attempt.lock?.let { if (it.isHeld) it.release() }
    }

    private inner class Browse(val results: (List<LanHost>, String?, Boolean) -> Unit) :
        NsdManager.DiscoveryListener {
        var lock: WifiManager.MulticastLock? = null
        val available = mutableSetOf<String>()
        val pending = ArrayDeque<NsdServiceInfo>()
        val resolved = linkedMapOf<String, LanHost>()

        fun publish(scanning: Boolean, error: String? = null) = results(
            resolved.values.distinctBy { it.address }.sortedBy { it.label.lowercase() }, error, scanning,
        )

        override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
            main.post {
                if (current === this) {
                    publish(false, "Could not browse the LAN (Android error $errorCode). You can still enter an address.")
                    stop()
                }
            }
        }

        override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) = Unit
        override fun onDiscoveryStarted(serviceType: String) = Unit
        override fun onDiscoveryStopped(serviceType: String) = Unit

        override fun onServiceFound(service: NsdServiceInfo) {
            main.post {
                if (current === this && available.add(service.serviceName)) {
                    pending.addLast(service)
                    resolveNext()
                }
            }
        }

        override fun onServiceLost(service: NsdServiceInfo) {
            main.post {
                if (current === this) {
                    available.remove(service.serviceName)
                    resolved.remove(service.serviceName)
                    publish(true)
                }
            }
        }
    }

    @Suppress("DEPRECATION")
    private fun resolveNext() {
        if (resolving != null) return
        val attempt = current ?: return
        val nsd = manager ?: return
        val item = generateSequence { attempt.pending.removeFirstOrNull() }
            .firstOrNull { it.serviceName in attempt.available } ?: return
        val callback = object : NsdManager.ResolveListener {
            override fun onResolveFailed(info: NsdServiceInfo, code: Int) = finish(null)
            override fun onServiceResolved(info: NsdServiceInfo) = finish(info)
            fun finish(info: NsdServiceInfo?) {
                main.post {
                    if (resolving !== this) return@post
                    resolving = null
                    if (current === attempt && info != null && item.serviceName in attempt.available) {
                        endpoint(info)?.let { attempt.resolved[item.serviceName] = LanHost(item.serviceName.take(96), it) }
                        attempt.publish(true)
                    }
                    resolveNext()
                }
            }
        }
        resolving = callback
        try { nsd.resolveService(item, callback) } catch (_: IllegalArgumentException) { callback.finish(null) }
        catch (_: SecurityException) { callback.finish(null) }
    }

    @Suppress("DEPRECATION")
    private fun endpoint(info: NsdServiceInfo): String? {
        if (info.port !in 1..65535) return null
        val addresses = if (Build.VERSION.SDK_INT >= 34) info.hostAddresses else listOfNotNull(info.host)
        val connection = app.getSystemService(ConnectivityManager::class.java)
        val links = connection?.getLinkProperties(connection.activeNetwork)?.linkAddresses.orEmpty()
        val address = addresses.filterNot { it.isAnyLocalAddress || it.isLoopbackAddress || it.isMulticastAddress }
            .minByOrNull { candidate ->
                val onLink = links.any { local ->
                    onSameNetwork(local.address.address, candidate.address, local.prefixLength)
                }
                val family = if (candidate is Inet4Address) 0 else if (candidate.isLinkLocalAddress) 2 else 1
                family + if (onLink) 0 else 4
            } ?: return null
        val host = address.hostAddress ?: return null
        return if (address is Inet6Address) {
            val scope = if (address.scopeId > 0) "%${address.scopeId}" else ""
            "[${host.substringBefore('%')}$scope]:${info.port}"
        } else "$host:${info.port}"
    }

    companion object {
        private const val TYPE = "_streetlight._udp."

        fun onSameNetwork(a: ByteArray, b: ByteArray, prefix: Int): Boolean {
            if (a.size != b.size || prefix !in 1..(a.size * 8)) return false
            for (i in 0 until prefix / 8) if (a[i] != b[i]) return false
            val extra = prefix % 8
            if (extra == 0) return true
            val mask = 0xff shl (8 - extra)
            return (a[prefix / 8].toInt() xor b[prefix / 8].toInt()) and mask == 0
        }
    }
}
