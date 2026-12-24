package dev.streetlight.android

import android.content.Context
import android.content.res.Configuration
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.Build
import android.os.PowerManager
import org.json.JSONObject

internal data class DeliveryStats(
    val delivered: Long,
    val lost: Long,
    val repaired: Long,
    val waitingForKeyframe: Boolean,
    val longestGapMs: Int,
    val longestRecoveryMs: Int,
    val rttMs: Int,
) {
    companion object {
        fun parse(raw: JSONObject): DeliveryStats = DeliveryStats(
            raw.optLong("video_frames_delivered").coerceAtLeast(0),
            raw.optLong("frames_lost").coerceAtLeast(0),
            raw.optLong("frames_recovered").coerceAtLeast(0),
            raw.optBoolean("awaiting_keyframe"),
            millis(raw, "max_video_gap_ms"),
            millis(raw, "max_recovery_ms"),
            millis(raw, "rtt_ms"),
        )

        private fun millis(raw: JSONObject, key: String): Int =
            raw.optDouble(key, 0.0).takeIf { it.isFinite() && it >= 0.0 }?.toInt() ?: 0
    }
}

/** How the stream does, in the words and numbers every viewer shows (UX-3). */
internal data class StreamHealth(val lines: List<String>, val problem: String?) {
    companion object {
        fun parse(raw: JSONObject): StreamHealth {
            val lines = raw.optJSONArray("lines")
            return StreamHealth(List(lines?.length() ?: 0) { lines!!.getString(it) },
                if (raw.isNull("problem")) null else raw.getString("problem"))
        }
    }
}

internal enum class DiagnosticOutcome(val label: String) {
    IDLE("No connection yet"),
    IN_PROGRESS("Connection in progress"),
    PLAYING("Playback active"),
    ENDED("Session closed"),
    ADDRESS("Invalid host address"),
    NATIVE("Android native library unavailable"),
    CONNECTION("Connection interrupted or unavailable"),
    IDENTITY("Host identity could not be verified"),
    PAIRING("Pairing was not approved or failed"),
    PERMISSION("Host did not allow the operation"),
    STARTUP("Stream could not start"),
    DECODER("Hardware video playback failed"),
    NO_VIDEO("No picture received"),
    HOST_ENDED("The host ended the stream");

    companion object {
        fun from(phase: ViewerModel.Phase, detail: String): DiagnosticOutcome {
            // Map text to categories for reporting. Never retain the detail.
            if (detail.contains("identity changed", true)) return IDENTITY
            if (listOf("not allowed", "denied", "sharing is paused", "no longer trusts", "permission")
                    .any { detail.contains(it, true) }) return PERMISSION
            return when (phase) {
                ViewerModel.Phase.Connecting, ViewerModel.Phase.Reconnecting -> CONNECTION
                ViewerModel.Phase.Pairing -> PAIRING
                ViewerModel.Phase.Starting, ViewerModel.Phase.ChooseDisplay -> STARTUP
                ViewerModel.Phase.Viewing -> DECODER
                else -> CONNECTION
            }
        }
    }
}

/**
 * A deliberately typed export. There is no host name, endpoint, fingerprint,
 * identity, PIN, raw exception, screen image, or input/clipboard field.
 */
internal data class DiagnosticSnapshot(
    val outcome: DiagnosticOutcome,
    val video: VideoSpec? = null,
    val playback: VideoMetrics? = null,
    val delivery: DeliveryStats? = null,
    val audio: AudioMetrics? = null,
    val thermal: Int? = null,
) {
    fun render(environment: DiagnosticEnvironment): String = buildString {
        appendLine("Streetlight Android diagnostic report")
        appendLine("Android API ${environment.api}")
        safeToken(environment.device)?.let { appendLine("Device model $it") }
        safeToken(environment.abi)?.let { appendLine("ABI $it") }
        appendLine("Connection transport ${environment.network.label}")
        appendLine("Window orientation ${environment.orientation.label}")
        appendLine("Status ${outcome.label}")
        video?.let { appendLine("Negotiated video ${it.label}") }
        playback?.let {
            safeToken(it.decoder)?.let { decoder -> appendLine("Hardware decoder $decoder") }
            if (it.firstFrameMs >= 0) appendLine("First presented frame ${it.firstFrameMs} ms")
            appendLine("MediaCodec received ${it.received}, decoded ${it.decoded}, presented ${it.presented}")
            appendLine("Decoder errors ${it.errors}")
        }
        delivery?.let {
            appendLine("Transport delivered ${it.delivered}, lost ${it.lost}, repaired ${it.repaired}")
            appendLine("Waiting for keyframe ${if (it.waitingForKeyframe) "yes" else "no"}")
            appendLine("Longest transport gap ${it.longestGapMs} ms, recovery ${it.longestRecoveryMs} ms")
            appendLine("Latest control RTT ${it.rttMs} ms")
        }
        audio?.let { appendLine("Audio underruns ${it.underruns}, concealed packets ${it.concealed}") }
        thermal?.let { appendLine("Android thermal status $it") }
    }.trimEnd()

    private fun safeToken(value: String?): String? =
        value?.takeIf { it.length in 1..80 && it.all { c -> c in 'a'..'z' || c in 'A'..'Z' ||
            c in '0'..'9' || c in ".-_ " } }
}

internal data class DiagnosticEnvironment(
    val api: Int,
    val device: String,
    val abi: String?,
    val network: Network,
    val orientation: Orientation,
) {
    enum class Network(val label: String) { WIFI("Wi-Fi"), ETHERNET("Ethernet"), CELLULAR("Cellular"), OTHER("Other or unknown") }
    enum class Orientation(val label: String) { PORTRAIT("Portrait"), LANDSCAPE("Landscape"), UNKNOWN("Unknown") }

    companion object {
        fun read(context: Context): DiagnosticEnvironment {
            val manager = context.getSystemService(ConnectivityManager::class.java)
            val caps = manager?.getNetworkCapabilities(manager.activeNetwork)
            val network = when {
                caps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true -> Network.WIFI
                caps?.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) == true -> Network.ETHERNET
                caps?.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) == true -> Network.CELLULAR
                else -> Network.OTHER
            }
            val orientation = when (context.resources.configuration.orientation) {
                Configuration.ORIENTATION_LANDSCAPE -> Orientation.LANDSCAPE
                Configuration.ORIENTATION_PORTRAIT -> Orientation.PORTRAIT
                else -> Orientation.UNKNOWN
            }
            return DiagnosticEnvironment(Build.VERSION.SDK_INT, Build.MODEL, Build.SUPPORTED_ABIS.firstOrNull(), network, orientation)
        }

        fun thermal(context: Context) = context.getSystemService(PowerManager::class.java)?.currentThermalStatus
    }
}
