package dev.streetlight.android

import android.view.Display
import android.hardware.display.DisplayManager
import android.graphics.BitmapFactory
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import android.app.Application
import android.content.ClipboardManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.Surface
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/** A host's QR code or link (TRUST-2). Only for showing: the core checks the link as it uses it. */
internal data class PairingLink(val text: String, val name: String, val address: String) {
    companion object {
        fun isLink(text: String) = text.trim().startsWith("streetlight:", ignoreCase = true)

        fun parse(text: String): PairingLink? = runCatching {
            val uri = android.net.Uri.parse(text.trim())
            val address = uri.getQueryParameter("a")?.take(80)?.ifEmpty { null } ?: return null
            if (isLink(text)) PairingLink(text.trim(), uri.getQueryParameter("n")?.take(40)?.ifBlank { null } ?: address, address) else null
        }.getOrNull()
    }
}

internal object Endpoint {
    /** Rust resolves the address on its worker. This only validates its syntax. */
    fun parse(raw: String): String {
        val value = raw.trim()
        require(value.isNotEmpty() && value.none { it.isWhitespace() || it in "/@?#\\" }) {
            "Enter a hostname or IP address."
        }
        fun port(s: String) = require(s.isNotEmpty() && s.all { it in '0'..'9' } && s.toIntOrNull() in 1..65535) {
            "Enter a port from 1 to 65535."
        }
        if (value.startsWith("[")) {
            val close = value.indexOf(']')
            require(close > 1 && value.substring(1, close).contains(':')) { "Use [IPv6]:port for IPv6 with a port." }
            if (close + 1 < value.length) {
                require(value[close + 1] == ':') { "Use [IPv6]:port for IPv6 with a port." }
                port(value.substring(close + 2))
            }
        } else {
            require('[' !in value && ']' !in value) { "Use [IPv6]:port for IPv6 with a port." }
            if (value.count { it == ':' } == 1) {
                require(value.substringBefore(':').isNotBlank()) { "Enter a hostname or IP address." }
                port(value.substringAfter(':'))
            }
        }
        return value
    }
}

internal fun JSONObject?.hasExtension(id: Int): Boolean {
    val list = this?.optJSONArray("extensions") ?: return false
    return (0 until list.length()).any { list.optInt(it) == id }
}

/** The game the host keeps running (GAME-2): live on a stream, or kept for [keepSeconds]. */
internal data class HostGame(val id: String, val name: String, val live: Boolean, val keepSeconds: Long?) {
    /** Whether a viewer coming back for [app] should resume it: kept, not live, with time left. */
    fun resumes(app: String?): Boolean = app == id && !live && (keepSeconds ?: 0) >= 3

    companion object {
        fun parse(json: String): HostGame? = runCatching {
            val game = org.json.JSONObject(json)
            HostGame(game.getString("id"), game.getString("name"), game.getBoolean("live"),
                if (game.isNull("keep_seconds")) null else game.getLong("keep_seconds"))
        }.getOrNull()
    }
}

/** An entry in the host's app list. The host lists more than the desktop only to devices it lets start apps. */
internal data class HostApp(val id: String, val name: String) {
    companion object {
        /** The apps to offer, without the plain desktop, which the viewer offers on its own. */
        fun launchable(json: String): List<HostApp> = runCatching {
            val list = org.json.JSONArray(json)
            List(list.length()) { list.getJSONObject(it) }
                .map { HostApp(it.getString("id"), it.getString("name")) }
                .filter { it.id.isNotEmpty() && it.id != "desktop" }
        }.getOrDefault(emptyList())

        /** A JPEG or PNG the host sent, scaled down to tile size. */
        fun decode(bytes: ByteArray): ImageBitmap? {
            val jpeg = bytes.size > 3 && bytes[0] == 0xff.toByte() && bytes[1] == 0xd8.toByte() && bytes[2] == 0xff.toByte()
            val png = bytes.size > 8 && bytes[0] == 0x89.toByte() && bytes[1] == 'P'.code.toByte()
            if (!jpeg && !png) return null
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
            var sample = 1
            while (bounds.outWidth / (sample * 2) >= 460) sample *= 2
            val options = BitmapFactory.Options().apply { inSampleSize = sample }
            return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)?.asImageBitmap()
        }
    }
}

internal data class HostDisplay(val id: String?, val label: String, val detail: String, val rect: DesktopRect? = null) {
    // A null ID in an advertised list represents the explicit all-displays target.
    fun wireTarget(): String = if (id == null) JSONObject.quote("All") else JSONObject().put("Display", id).toString()
}

/** The host moves files with viewers (DESK-4). */
private const val FILE_TRANSFER = 4
/** H.264 4:4:4 from the host's CPU, for Sharp text (DESK-5) */
private const val FULL_CHROMA = 8
private const val TEXT_INPUT = 26
private const val PEN_INPUT = 27

internal class ViewerModel(app: Application) : AndroidViewModel(app) {
    /** [Busy]: another viewer has the desktop, and this device may ask to watch; [Asking]: it asked (DESK-6) */
    enum class Phase { Idle, Connecting, Pairing, Starting, ChooseDisplay, Busy, Asking, Viewing, Reconnecting, Stopping }

    enum class Quality(val label: String, val kbps: Int) {
        Economy("Economy", 2_500), Balanced("Balanced", 5_000), Sharp("Sharp", 8_000),
    }

    private val prefs = app.getSharedPreferences("streetlight-viewer", 0)
    private val profileRoot = File(app.noBackupFilesDir, "streetlight-client")
    internal var dataDir = profileRoot
    private val main = Handler(Looper.getMainLooper())
    private var session: NativeSession? = null
    private var work: Job? = null
    private var surface: Surface? = null
    private var surfaceVersion = 0
    private var attachedGeneration = 0L
    private var surfaceMissingSince = 0L
    private val playback = VideoPlayback()
    private val sound = AudioPlayback(app.applicationContext)
    private var soundVersion = 0
    private var requestedAt = 0L
    private var attachedAt = 0L
    private var connectedEndpoint: String? = null
    private var observedPeer: NativeSession? = null
    private var keyboardMouse = false
    private var touchSupported = false
    private var clipboardSupported = false
    /** Formatted text and pictures too (DESK-3) */
    var richClipboard by mutableStateOf(false)
        private set
    private var chatSupported = false
    private var filesSupported = false
    /** Files to and from the host, kept through a reconnect (DESK-4) */
    val files = ViewerFiles(app.cacheDir, app.contentResolver, viewModelScope)
    private var windowFocused = false
    private var focusRevision = 0L
    var clipboardBusy by mutableStateOf(false)
        private set
    var clipboardStatus by mutableStateOf<String?>(null)
        private set
    val canReadClipboard get() = clipboardSupported && stream?.clipboardRead == true
    val canWriteClipboard get() = clipboardSupported && stream?.clipboardWrite == true
    val canChat get() = chatSupported && stream?.chat == true
    private var localVideo = emptySet<VideoProfile>()
    private var sharedVideo by mutableStateOf(emptySet<VideoProfile>())
    private var activeVideo: VideoProfile? = null
    private var recoveryVideo = emptyList<VideoProfile>()
    private var hadPicture = false
    private var lastDiagnostic = DiagnosticSnapshot(DiagnosticOutcome.IDLE)
    private var liveDelivery: DeliveryStats? = null
    internal var health by mutableStateOf<StreamHealth?>(null)
        private set
    /** Whether the statistics show over the picture (UX-3) */
    var showHealth by mutableStateOf(false)
    internal fun videoDelivery(): DeliveryStats? = liveDelivery
    var videoMode by mutableStateOf(VideoMode.STANDARD)
        private set
    /** The codec asked for first; H.264 when it doesn't play. */
    var preferred by mutableStateOf(VideoCodec.AVC)
        private set
    val preferHevc get() = preferred == VideoCodec.HEVC
    /** What to tell the person while the PC is locked (DESK-13) */
    var lockMessage by mutableStateOf<String?>(null)
        private set
    var videoNotice by mutableStateOf<String?>(null)
        private set
    val canChooseSmooth get() = sharedVideo.any { it.mode == VideoMode.SMOOTH }
    val canChooseHevc get() = VideoProfile(videoMode, VideoCodec.HEVC) in sharedVideo
    val canChooseAvc get() = VideoProfile(videoMode, VideoCodec.AVC) in sharedVideo
    val canChooseSharp get() = VideoProfile(videoMode, VideoCodec.SHARP) in sharedVideo
    var controlling by mutableStateOf(false)
        private set
    var directTouch by mutableStateOf(false)
        private set
    var actualPixels by mutableStateOf(false)
        private set
    var pictureReset by mutableStateOf(0)
        private set
    val canControl get() = stream?.control == true && keyboardMouse
    val canTouch get() = touchSupported && (selectedDisplay == null || selectedDisplay?.id != null)
    fun displayMask() = DisplayMask(if (selectedDisplay?.id == null && selectedDisplay != null)
        displays.mapNotNull { it.rect } else emptyList())
    /** The device as a trackpad for a saved computer, apart from the viewer's own session (DESK-14) */
    val pad = RemotePad(viewModelScope)
    private val discovery = HostDiscovery(app.applicationContext)

    var savedHosts by mutableStateOf(emptyList<SavedHost>())
        private set
    var nearbyHosts by mutableStateOf(emptyList<LanHost>())
        private set
    var discoveryStatus by mutableStateOf<String?>(null)
        private set
    var scanning by mutableStateOf(false)
        private set
    var quality by mutableStateOf(Quality.Sharp)
        private set
    var displays by mutableStateOf(emptyList<HostDisplay>())
        private set
    var selectedDisplay by mutableStateOf<HostDisplay?>(null)
        private set
    /** The host's apps, when this device may start them, and the one on screen (null: the desktop). */
    var apps by mutableStateOf(emptyList<HostApp>())
        private set
    var runningApp by mutableStateOf<String?>(null)
        private set
    /** The game the host keeps running, as last asked. */
    var hostGame by mutableStateOf<HostGame?>(null)
        private set
    private var appSessions = false
    /** Others can watch the desktop, and control moves between viewers (DESK-6). */
    private var multiViewer = false
    /** The stream being saved on this device, and what the last recording saved (DESK-15) */
    var recording by mutableStateOf<RecordingStatus?>(null)
        private set
    var recordingNote by mutableStateOf<String?>(null)
        private set
    private var recordingJob: Job? = null

    /** This device's microphone on the PC (GAME-10): the host has one for it, and it's on */
    var microphoneOffered by mutableStateOf(false)
        private set
    var microphoneOn by mutableStateOf(false)
        private set
    private var microphoneBusy = false
    private var microphone: MicrophoneCapture? = null
    /** Who else is in the stream, and who asks */
    var room by mutableStateOf<ViewerRoom?>(null)
        private set
    var roomMessage by mutableStateOf<String?>(null)
        private set
    /** The host can give the desktop a monitor of its own that turns with this screen (DESK-2). */
    private var resizableMonitor = false
    val canChooseOwnMonitor get() = resizableMonitor
    var ownMonitor by mutableStateOf(false)
        private set
    /** The host's monitors go dark, which needs the desktop on a monitor of its own (DESK-8). */
    private var privacySupported = false
    /** The host types any text (DESK-11), so the keyboard may correct, dictate and offer emoji. */
    var typesText = false
        private set
    /** The host takes a pen as a drawing tablet (DESK-12). */
    var takesPen = false
        private set
    val canChoosePrivacy get() = privacySupported && resizableMonitor
    var privacy by mutableStateOf(PrivacyScreen.OFF)
        private set
    /** The picture's room on screen in pixels, and the resize waiting for it to hold */
    private var pictureRoom: Pair<Int, Int>? = null
    private var resizeJob: Job? = null
    /** Pictures for [apps], from the host itself. */
    var artwork by mutableStateOf(emptyMap<String, ImageBitmap>())
        private set
    // The app the next stream asks for. A new connection clears it: a reconnect never relaunches one.
    private var wantedApp: String? = null

    /** Whether frames that arrive unevenly show evenly, or as soon as they can (GAME-8) */
    var smooth by mutableStateOf(prefs.getBoolean("smooth", false))
        private set

    fun chooseSmooth(on: Boolean) {
        smooth = on
        prefs.edit().putBoolean("smooth", on).apply()
        askForRate()
        val peer = session ?: return
        viewModelScope.launch { runCatching { peer.smooth(on) } }
    }

    /** A controller drawn over the picture (GAME-6), while this device controls or plays along */
    var touchControls by mutableStateOf(prefs.getBoolean("touch_controls", false))
        private set
    var touchLayout by mutableStateOf(TouchLayout())
    var touchEditing by mutableStateOf(false)
        private set
    /** The control picked while editing */
    var touchSelected by mutableStateOf<String?>(null)
    val canTouchPlay get() = canControl || playsAlong
    val touchShown get() = phase == Phase.Viewing && (touchEditing || (touchControls && (controlling || playsAlong)))

    fun chooseTouchControls(on: Boolean) {
        touchControls = on
        prefs.edit().putBoolean("touch_controls", on).apply()
        if (on) loadTouchLayout() else controllers.leaveScreen()
    }

    private fun loadTouchLayout() { if (!touchEditing) keepTouchLayout(null) }

    /** [layout] is kept for the game on screen, and `{}` puts the usual one back. */
    private fun keepTouchLayout(layout: String?, done: () -> Unit = {}) {
        val peer = session ?: return
        val app = runningApp ?: "desktop"
        viewModelScope.launch {
            try {
                val kept = peer.touchLayout(app, layout)
                if (session !== peer || app != (runningApp ?: "desktop")) return@launch
                touchLayout = kept
                done()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (session === peer && layout != null) note(failure.message ?: "The controls could not be kept.")
            }
        }
    }

    fun editTouch() {
        pauseControl()
        keepTouchLayout(null) { touchSelected = null; touchEditing = true }
    }

    fun endTouchEditing(save: Boolean) {
        if (save) keepTouchLayout(touchLayout.json()) { touchEditing = false }
        else { touchEditing = false; loadTouchLayout() }
    }

    fun resetTouchLayout() { touchSelected = null; keepTouchLayout("{}") }

    /** The host's pointer (GAME-7), which this device draws */
    fun pointer(generation: Long, out: IntArray) = session?.pointer(generation, out) == true
    fun pointerImage(shape: Int) = session?.pointerImage(shape)
    /** A game takes this device's mouse, but not on a picture of several monitors. */
    val mouseCanBeTaken get() = controlling && !(selectedDisplay != null && selectedDisplay?.id == null)

    /** Sends the on-screen controller as it is now. */
    fun touched(pad: Long): Boolean {
        val info = stream ?: return false
        if (touchEditing || !(controlling || playsAlong)) return false
        return session?.touchInput(info.generation, pad, controllers.numberOnScreen() ?: return false) == true
    }

    /** What this device remembers for the host's games (GAME-12), by app id */
    var gameSettings by mutableStateOf<Map<String, GameSettings>>(emptyMap())
        private set
    /** This device's own choices, while a game's settings stand in for them */
    private var everyday: Triple<VideoMode, VideoCodec, Quality>? = null

    /** A game's own settings take over as it starts, and this device's choices come back after. */
    private fun useSettings(app: String?) {
        everyday?.let { (mode, codec, own) -> videoMode = mode; preferred = codec; quality = own }
        everyday = null
        val settings = gameSettings[app ?: return] ?: return
        everyday = Triple(videoMode, preferred, quality)
        settings.mode?.let { videoMode = it }
        settings.codec?.let { preferred = it }
        settings.quality?.let { quality = it }
    }

    /** Controllers change at once in a game on screen; the picture changes at its next start. */
    fun saveGameSettings(app: HostApp, settings: GameSettings) {
        val peer = session ?: return
        viewModelScope.launch {
            try {
                val kept = peer.gameSettings(app.id, settings)
                if (session === peer) gameSettings = gameSettings + (app.id to kept)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (session === peer) note(failure.message ?: "The settings could not be kept.")
            }
        }
    }

    fun offersVideo(mode: VideoMode) = VideoCodec.entries.any { VideoProfile(mode, it) in sharedVideo }
    fun offersVideo(codec: VideoCodec) = VideoMode.entries.any { VideoProfile(it, codec) in sharedVideo }
    private var appsLoaded: NativeSession? = null
    var retrySeconds by mutableStateOf(0)
        private set
    var muted by mutableStateOf(true)
        private set
    var audioMetrics by mutableStateOf<AudioMetrics?>(null)
        private set
    var audioIssue by mutableStateOf<String?>(null)
        private set

    var address by mutableStateOf(prefs.getString("last_address", "").orEmpty())
    var phase by mutableStateOf(Phase.Idle)
        private set
    var hostName by mutableStateOf<String?>(null)
        private set
    var hostFingerprint by mutableStateOf<String?>(null)
        private set
    var pin by mutableStateOf<String?>(null)
        private set
    var stream by mutableStateOf<VideoSpec?>(null)
        private set
    // Keep the Android view attached as codecs change on a pinned connection.
    // The renderer still starts a fresh worker for every stream generation.
    var viewportSpec by mutableStateOf<VideoSpec?>(null)
        private set
    var metrics by mutableStateOf(VideoMetrics())
        private set
    var error by mutableStateOf<String?>(null)
        private set

    init { loadProfiles() }

    fun scan() {
        if (phase != Phase.Idle || scanning) return
        discovery.scan { found, problem, busy ->
            nearbyHosts = found
            scanning = busy
            discoveryStatus = problem ?: if (!busy && found.isEmpty()) "No Streetlight hosts found on this network." else null
        }
    }

    fun openPad(host: SavedHost) {
        if (phase != Phase.Idle) return
        stopDiscovery()
        pad.open(host, dataDir)
    }

    fun stopDiscovery() {
        discovery.stop()
        scanning = false
    }

    private fun loadProfiles() {
        viewModelScope.launch {
            savedHosts = try {
                HostProfiles.load(dataDir)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: IllegalStateException) {
                emptyList()
            } catch (_: LinkageError) {
                emptyList()
            }
        }
    }

    fun editHost(host: SavedHost, alias: String, endpoint: String) = editDirectory {
        check(HostProfiles.edit(dataDir, host, alias, endpoint)) { "Could not save those profile changes." }
    }

    /** Nothing answers a wake packet: a scan finds the computer once it's awake (REACH-1). */
    fun wakeHost(host: SavedHost) = editDirectory {
        discoveryStatus = "Waking ${host.label}…"
        try {
            val through = HostProfiles.wake(dataDir, host, Build.MODEL.take(60))
            discoveryStatus = "Asked ${host.label} to wake${through?.let { ", through $it" }.orEmpty()}. Give it a moment, then connect."
        } catch (failure: Exception) {
            discoveryStatus = null
            throw failure
        }
    }

    fun testNetwork(host: SavedHost) = editDirectory {
        discoveryStatus = "Testing the network to ${host.label}…"
        try {
            discoveryStatus = "${host.label}: ${HostProfiles.testNetwork(dataDir, host, Build.MODEL.take(60))}"
        } catch (failure: Exception) {
            discoveryStatus = null
            throw failure
        }
    }

    fun forgetHost(host: SavedHost) = editDirectory {
        check(HostProfiles.forget(dataDir, host)) { "That profile no longer exists." }
    }

    private fun editDirectory(edit: suspend () -> Unit) {
        if (phase != Phase.Idle) return
        viewModelScope.launch {
            try {
                edit()
                loadProfiles()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                error = reason(failure)
            }
        }
    }

    fun connect() = if (PairingLink.isLink(address)) accept(address) else dial(address, null)

    /** Pairs by a host's link (TRUST-2), then connects as to any saved computer. */
    fun accept(link: String) {
        if (phase != Phase.Idle) return
        stopDiscovery()
        address = ""
        error = null
        phase = Phase.Connecting
        work = viewModelScope.launch {
            val host = try {
                withContext(Dispatchers.IO) { JSONObject(RustBindings.acceptInvitation(link, Build.MODEL.take(60), dataDir.absolutePath)) }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                phase = Phase.Idle
                error = reason(failure)
                return@launch
            } catch (_: LinkageError) {
                phase = Phase.Idle
                error = "Could not load the Streetlight native library."
                return@launch
            }
            phase = Phase.Idle
            dial(host.getString("address"), host.getString("fingerprint"))
        }
    }

    fun connect(host: SavedHost) = dial(host.route, host.fingerprint)
    fun connect(host: LanHost) = dial(host.address, null)

    private fun dial(raw: String, expected: String?) {
        if (phase != Phase.Idle) return
        stopDiscovery()
        error = null
        metrics = VideoMetrics()
        videoNotice = null
        videoMode = VideoMode.STANDARD
        preferred = VideoCodec.AVC
        liveDelivery = null
        wantedApp = null
        val endpoint = try { Endpoint.parse(raw) } catch (invalid: IllegalArgumentException) {
            error = invalid.message
            lastDiagnostic = snapshot(DiagnosticOutcome.ADDRESS)
            return
        }
        phase = Phase.Connecting
        address = endpoint
        connectedEndpoint = endpoint
        val peer = try { NativeSession() } catch (_: LinkageError) {
            phase = Phase.Idle
            error = "Could not load the Streetlight native library."
            lastDiagnostic = snapshot(DiagnosticOutcome.NATIVE)
            return
        }
        session = peer
        peer.setClipboardForeground(windowFocused)
        work = viewModelScope.launch {
            try {
                localVideo = withContext(Dispatchers.IO) { HardwareVideo.profiles() }
                check(localVideo.isNotEmpty()) { "No hardware H.264 or HEVC decoder supports Streetlight video." }
                val welcome = peer.connect(endpoint, Build.MODEL.take(60), dataDir, viewerCaps(), expected)
                if (session !== peer) return@launch
                hostName = welcome.getString("host_name")
                hostFingerprint = welcome.getString("host_fingerprint")
                if (!welcome.getBoolean("paired")) {
                    val approval = RustBindings.randomPin()
                    pin = approval
                    phase = Phase.Pairing
                    check(peer.pair(approval)) { "Pairing declined or the PIN did not match." }
                    if (session !== peer) return@launch
                }
                pin = null
                if (dataDir == profileRoot) prefs.edit().putString("last_address", endpoint).apply()
                loadProfiles()
                appSessions = welcome.optJSONObject("capabilities").hasExtension(21)
                resizableMonitor = welcome.optJSONObject("capabilities").hasExtension(23)
                if (!resizableMonitor) ownMonitor = false
                privacySupported = welcome.optJSONObject("capabilities").hasExtension(PrivacyScreen.CAPABILITY)
                if (!canChoosePrivacy) privacy = PrivacyScreen.OFF
                beginView(peer, welcome.optJSONObject("capabilities"))
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (session === peer) finish(reason(failure), graceful = false)
            }
        }
    }

    private suspend fun beginView(peer: NativeSession, capabilities: JSONObject?, chooseDisplay: Boolean = false) {
        phase = Phase.Starting
        keyboardMouse = capabilities?.optBoolean("keyboard_mouse") == true
        touchSupported = capabilities?.optBoolean("touch") == true
        val offered = capabilities?.getJSONArray("codecs") ?: JSONArray().put(VideoCodec.AVC.wire)
        val extensions = capabilities?.optJSONArray("extensions")
        clipboardSupported = extensions != null && (0 until extensions.length()).any {
            extensions.optInt(it) == ClipboardText.CAPABILITY
        }
        richClipboard = clipboardSupported && (0 until extensions!!.length()).any { extensions.optInt(it) == RichClip.CAPABILITY }
        chatSupported = extensions != null && (0 until extensions.length()).any {
            extensions.optInt(it) == ChatUpdate.CAPABILITY
        }
        filesSupported = extensions != null && (0 until extensions.length()).any { extensions.optInt(it) == FILE_TRANSFER }
        multiViewer = capabilities.hasExtension(ViewerRoom.CAPABILITY)
        typesText = capabilities.hasExtension(TEXT_INPUT)
        takesPen = capabilities.hasExtension(PEN_INPUT)
        val wireNames = (0 until offered.length()).map { offered.getString(it) }.toSet()
        // Sharp text needs the host's 4:4:4 encoder, and H.264 to fall back to.
        val fullChroma = extensions != null && (0 until extensions.length()).any { extensions.optInt(it) == FULL_CHROMA }
        sharedVideo = localVideo.filter {
            if (it.codec == VideoCodec.SHARP) fullChroma && VideoCodec.AVC.wire in wireNames else it.codec.wire in wireNames
        }.toSet()
        check(sharedVideo.isNotEmpty()) { "This computer and Android device do not share a hardware video codec." }
        var default: HostDisplay? = null
        displays = emptyList()
        selectedDisplay = null
        if (capabilities != null) {
            check(capabilities.getBoolean("mirror")) { "This host does not offer display mirroring." }
            if (extensions != null && (0 until extensions.length()).any { extensions.optInt(it) == 1 }) {
                default = refreshDisplays(peer)
                if (chooseDisplay || default == null) {
                    waitForDisplay(peer, if (chooseDisplay) "The display layout changed. Choose a display again."
                        else "The host has no shareable displays.")
                    return
                }
            }
        }
        startStream(peer, default)
    }

    private suspend fun refreshDisplays(peer: NativeSession): HostDisplay? {
        val inventory = peer.displays()
        val screens = inventory.getJSONArray("displays")
        val available = List(screens.length()) { index ->
            val screen = screens.getJSONObject(index)
            HostDisplay(screen.getString("id"), screen.getString("name"),
                "${screen.getInt("pixel_width")} × ${screen.getInt("pixel_height")}",
                DesktopRect(screen.getDouble("x"), screen.getDouble("y"),
                    screen.getDouble("width"), screen.getDouble("height")))
        }
        if (session === peer) {
            displays = if (inventory.optBoolean("all") && available.isNotEmpty())
                available + HostDisplay(null, "All displays", "") else available
        }
        return available.firstOrNull { it.id == inventory.optString("default_id") }
    }

    private fun waitForDisplay(peer: NativeSession, message: String) {
        if (session !== peer) return
        pauseControl()
        selectedDisplay = null
        viewportSpec = null
        surface = null
        phase = Phase.ChooseDisplay
        error = message
        watch(peer)
    }

    fun refreshDisplayChoices() {
        val peer = session ?: return
        if (phase != Phase.ChooseDisplay) return
        error = null
        phase = Phase.Starting
        work = viewModelScope.launch {
            try {
                refreshDisplays(peer)
                waitForDisplay(peer, if (displays.isEmpty()) "The host has no shareable displays." else "Choose a display.")
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (session === peer) finish(reason(failure), graceful = false)
            }
        }
    }

    private suspend fun startStream(
        peer: NativeSession,
        target: HostDisplay?,
        plans: List<VideoProfile> = VideoProfile.candidates(sharedVideo, videoMode, preferred),
        fellBack: Boolean = false,
    ) {
        check(plans.isNotEmpty()) { "No supported video settings for this computer." }
        requestedAt = SystemClock.elapsedRealtime()
        var lastFailure: Exception? = null
        val app = wantedApp
        peer.privacyScreen(privacy)
        peer.smooth(smooth)
        for ((index, plan) in plans.withIndex()) {
            if (session !== peer) return
            val result = try {
                if (app == null && ownMonitor) peer.start(plan.request(quality.kbps, ownMonitorSize(plan.mode)))
                else if (app == null) peer.start(plan.request(quality.kbps), target?.wireTarget())
                // An app gets a monitor of its own when the host can make one.
                else peer.start(plan.request(quality.kbps).put("app", app)
                    .also { it.getJSONObject("display").put("virtual_display", true) })
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                val message = failure.message.orEmpty()
                if (message.contains("host busy") && multiViewer && app == null) {
                    // Another viewer has the desktop: this device can ask it to let it watch.
                    phase = Phase.Busy
                    return
                }
                // Avoid retrying approval, permission, connection, or capture errors as codec failures.
                if (index == plans.lastIndex || listOf("no shared codec", "encoder", "unsupported video format")
                        .none { message.contains(it, ignoreCase = true) }) throw failure
                lastFailure = failure
                continue
            }
            if (session !== peer) return
            val info = try {
                VideoSpec(result).also {
                    require(plan.accepts(it)) { "The host returned video outside the requested settings." }
                }
            } catch (failure: IllegalArgumentException) {
                peer.stop(result.getLong("generation"))
                lastFailure = failure
                continue
            }
            activeVideo = plan
            recoveryVideo = plans.drop(index + 1)
            videoNotice = if (fellBack || index > 0 || plan.mode != videoMode || plan.codec != preferred && preferred != VideoCodec.AVC)
                "Using ${info.label} instead." else null
            hadPicture = false
            liveDelivery = null
            stream = info
            clipboardStatus = null
            viewportSpec = info
            files.streamStarted(peer, info.generation, hostFingerprint.orEmpty(),
                send = filesSupported && info.fileReceive, receive = filesSupported && info.fileSend)
            surfaceMissingSince = SystemClock.elapsedRealtime()
            if (app == null) selectedDisplay = if (ownMonitor) null else target
            touchEditing = false
            runningApp = app
            loadTouchLayout()
            if (app != null && hostGame?.id != app) hostGame = null
            directTouch = false
            error = null
            metrics = VideoMetrics()
            phase = Phase.Viewing
            updateSound()
            offerMicrophone(peer)
            watch(peer)
            loadApps(peer)
            // Others can ask this device to watch only while it follows the room.
            if (multiViewer) roomAction(peer) { it.followViewers() }
            return
        }
        throw lastFailure ?: IllegalStateException("No supported video settings for this computer.")
    }

    /** Asks the viewer in control to let this device watch (DESK-6). */
    fun askToWatch() {
        val peer = session ?: return
        if (phase != Phase.Busy) return
        val plan = VideoProfile.candidates(sharedVideo, videoMode, preferred).firstOrNull() ?: return
        phase = Phase.Asking
        requestedAt = SystemClock.elapsedRealtime()
        work = viewModelScope.launch {
            try {
                val result = peer.watch(plan.request(quality.kbps), fullChroma = localVideo.any { it.codec == VideoCodec.SHARP })
                if (session !== peer) return@launch
                val info = VideoSpec(result)
                activeVideo = localVideo.firstOrNull { it.codec == info.codec && it.mode == videoMode } ?: plan
                recoveryVideo = emptyList()
                videoNotice = null
                hadPicture = false
                liveDelivery = null
                stream = info
                clipboardStatus = null
                viewportSpec = info
                files.streamStarted(peer, info.generation, hostFingerprint.orEmpty(),
                    send = filesSupported && info.fileReceive, receive = filesSupported && info.fileSend)
                surfaceMissingSince = SystemClock.elapsedRealtime()
                selectedDisplay = null
                runningApp = null
                directTouch = false
                error = null
                metrics = VideoMetrics()
                phase = Phase.Viewing
                updateSound()
                offerMicrophone(peer)
                watch(peer)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (session === peer) finish(reason(failure), graceful = false)
            }
        }
    }

    fun answerViewer(ask: ViewerRoom.Ask, allow: Boolean) { session?.let { peer -> roomAction(peer) { it.answerViewer(ask.id, allow) } } }
    fun giveControl(viewer: ViewerRoom.Viewer) { session?.let { peer -> roomAction(peer) { it.giveControl(viewer.id) } } }
    fun askToPlay() { session?.let { peer -> roomAction(peer) { it.askToPlay() } } }
    fun letPlay(viewer: ViewerRoom.Viewer, play: Boolean) { session?.let { peer -> roomAction(peer) { it.letPlay(viewer.id, play) } } }
    fun askControl() { session?.let { peer -> roomAction(peer) { it.askControl() } } }

    /** Turns the microphone on for the PC, or off (GAME-10), once Android has allowed it. The host is told first, and shows it. */
    fun toggleMicrophone() {
        val peer = session ?: return
        if (phase != Phase.Viewing || microphoneBusy) return
        microphoneBusy = true
        val on = !microphoneOn
        if (!on) endMicrophone()
        viewModelScope.launch {
            try {
                peer.setMicrophone(on)
                if (on && session === peer && phase == Phase.Viewing) {
                    microphone = MicrophoneCapture(peer::pushMicrophone) { viewModelScope.launch { microphoneStopped(peer) } }
                    microphoneOn = true
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (on) runCatching { peer.setMicrophone(false) }
                if (session === peer) note(failure.message ?: "The microphone can't be used.")
            } finally {
                microphoneBusy = false
            }
        }
    }

    private fun offerMicrophone(peer: NativeSession) {
        viewModelScope.launch { microphoneOffered = runCatching { peer.supportsMicrophone() }.getOrDefault(false) && session === peer }
    }

    fun microphoneRefused() = note("Streetlight may not use the microphone. Allow it in Android's settings for this app.")

    /** The host turned it off, or this device's microphone failed. */
    private suspend fun microphoneStopped(peer: NativeSession) {
        if (session !== peer || !microphoneOn) return
        endMicrophone()
        runCatching { peer.setMicrophone(false) }
    }

    private fun endMicrophone() {
        microphone?.close()
        microphone = null
        microphoneOn = false
    }

    private fun note(text: String) {
        recordingNote = text
        viewModelScope.launch { delay(6000); if (recordingNote == text) recordingNote = null }
    }

    /** Starts saving the stream, or stops and moves the files to Movies/Streetlight (DESK-15). */
    fun toggleRecording() {
        val peer = session ?: return
        if (phase != Phase.Viewing) return
        if (recording != null) {
            val last = recording
            viewModelScope.launch {
                val done = try { peer.recordStop() } catch (cancel: CancellationException) { throw cancel } catch (_: Exception) { null }
                endRecording(done ?: last)
            }
            return
        }
        val app = getApplication<Application>()
        val path = File(RecordingStatus.workFolder(app), RecordingStatus.fileName(hostName ?: "desktop")).path
        viewModelScope.launch {
            try {
                peer.recordStart(path)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                recordingNote = failure.message
                return@launch
            }
            if (session !== peer) return@launch
            recording = RecordingStatus.STARTING
            val notice = runCatching { peer.recordingNotice() }.getOrDefault(false)
            recordingNote = if (notice) "Recording. The host shows that this device records." else "Recording."
            recordingJob = launch {
                while (recording != null) {
                    delay(500)
                    val now = try { peer.recordStatus() } catch (cancel: CancellationException) { throw cancel } catch (_: Exception) { null }
                    if (recording == null || session !== peer) break
                    if (now != null && now.error == null) { recording = now; continue }
                    // Stopped with the stream, or by an error: the files so far stay.
                    val done = try { peer.recordStop() } catch (cancel: CancellationException) { throw cancel } catch (_: Exception) { null }
                    endRecording(done ?: now ?: recording)
                }
            }
        }
    }

    private fun endRecording(done: RecordingStatus?) {
        val job = recordingJob
        recordingJob = null
        val wasRecording = recording != null
        recording = null
        if (wasRecording && done != null) {
            val app = getApplication<Application>()
            viewModelScope.launch {
                val note = withContext(Dispatchers.IO) { RecordingStatus.publish(app, done) }
                recordingNote = note
                delay(8000)
                if (recordingNote == note) recordingNote = null
            }
        }
        job?.cancel()
    }

    private fun roomAction(peer: NativeSession, act: suspend (NativeSession) -> ViewerRoom) {
        viewModelScope.launch {
            try {
                val now = act(peer)
                if (session === peer) noteRoom(now)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (session === peer) roomMessage = failure.message
            }
        }
    }

    private fun noteRoom(now: ViewerRoom) {
        // Control went to another viewer: this device's input stops.
        if (room?.inControl == true && !now.inControl) pauseControl()
        room = now
        roomMessage = null
        playAlong()
    }

    /** This device watches, and its controllers play in the stream (GAME-13) */
    var playsAlong by mutableStateOf(false)
        private set

    /** While this device watches and may play, its controllers go to the host, and nothing else:
     * the core lets only those through. */
    private fun playAlong() {
        val info = stream
        val on = phase == Phase.Viewing && windowFocused && !controlling && info != null && room?.playsAlong == true
        if (on == playsAlong) return
        if (on) {
            if (session?.controlGate(info!!.generation, true) != true) return
            playsAlong = true
            loadTouchLayout()
            startControllers(info!!.generation)
        } else {
            playsAlong = false
            if (!controlling) stopControllers()
        }
    }

    private fun stopControllers() {
        controllerFeedback?.cancel()
        controllerFeedback = null
        controllers.stop()
        stream?.let { session?.controlGate(it.generation, false) }
    }

    /**
     * The room, and the stream this device watches: control and permissions move with a handoff,
     * and the stream can go on at another size under new keys.
     */
    private suspend fun followRoom(peer: NativeSession) {
        val old = stream ?: return
        val now = peer.viewers(old.generation)
        if (session !== peer || stream !== old) return
        val seen = ViewerRoom.parse(now.optJSONObject("room") ?: return)
        if (seen != room) noteRoom(seen) else playAlong()
        val permissions = now.optJSONObject("permissions")
        val width = now.optInt("width")
        val height = now.optInt("height")
        val next = old.copy(
            width = if (width > 0 && !seen.inControl) width else old.width,
            height = if (height > 0 && !seen.inControl) height else old.height,
            control = permissions?.optBoolean("control") ?: old.control,
            clipboardRead = permissions?.optBoolean("clipboard_read") ?: old.clipboardRead,
            clipboardWrite = permissions?.optBoolean("clipboard_write") ?: old.clipboardWrite,
            chat = permissions?.optBoolean("chat") ?: old.chat,
            fileReceive = permissions?.optBoolean("file_receive") ?: old.fileReceive,
            fileSend = permissions?.optBoolean("file_send") ?: old.fileSend,
        )
        if (next == old) return
        if (!next.control) pauseControl()
        stream = next
        if (next.width != old.width || next.height != old.height) {
            // A fresh decoder at the new size, from the next keyframe
            playback.detach()
            attachedGeneration = 0
            viewportSpec = next
            attachIfReady()
            try { peer.refresh(next.generation) } catch (cancel: CancellationException) { throw cancel } catch (_: Exception) {}
        }
    }

    fun chooseVideoMode(mode: VideoMode) {
        val next = VideoProfile.candidates(sharedVideo, mode, preferred).firstOrNull { it.mode == mode } ?: return
        chooseVideo(mode, next.codec)
    }

    private fun ownMonitorSize(mode: VideoMode) =
        pictureRoom?.let { (width, height) -> mode.fit(width, height) } ?: (mode.width to mode.height)

    /** The desktop on a monitor of its own, in this screen's shape, or the host's own screens. */
    fun chooseOwnMonitor(on: Boolean) {
        val peer = session ?: return
        val old = stream ?: return
        if (phase != Phase.Viewing || on == ownMonitor || (on && !canChooseOwnMonitor)) return
        ownMonitor = on
        if (!on) privacy = PrivacyScreen.OFF
        restartVideo(peer, old, VideoProfile.candidates(sharedVideo, videoMode, preferred), fallback = false)
    }

    fun choosePrivacy(mode: PrivacyScreen) {
        val peer = session ?: return
        val old = stream ?: return
        if (phase != Phase.Viewing || mode == privacy || (mode != PrivacyScreen.OFF && !canChoosePrivacy)) return
        privacy = mode
        if (mode != PrivacyScreen.OFF) ownMonitor = true
        restartVideo(peer, old, VideoProfile.candidates(sharedVideo, videoMode, preferred), fallback = false)
    }

    /**
     * The picture's room on screen as it lays out. A desktop on a monitor of its own gets that
     * shape once it has held for a moment: turning the device turns the monitor, windows and all.
     */
    fun pictureResized(width: Int, height: Int) {
        if (width < 64 || height < 64) return
        pictureRoom = width to height
        resizeJob?.cancel()
        val peer = session ?: return
        val old = stream ?: return
        val mode = activeVideo?.mode ?: return
        if (!ownMonitor || phase != Phase.Viewing || runningApp != null) return
        val size = mode.fit(width, height) ?: return
        if (size == old.width to old.height) return
        resizeJob = viewModelScope.launch {
            delay(400)
            val result = try {
                peer.resize(old.generation, size.first, size.second)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                videoNotice = "The host's monitor can't turn with the screen: ${failure.message.orEmpty()}"
                return@launch
            }
            if (session !== peer || stream !== old) return@launch
            val info = try { VideoSpec(result) } catch (failure: IllegalArgumentException) { return@launch }
            if (info.width == old.width && info.height == old.height) return@launch
            // A fresh decoder at the new size, from the next keyframe
            playback.detach()
            attachedGeneration = 0
            stream = info
            viewportSpec = info
            attachIfReady()
            try { peer.refresh(info.generation) } catch (cancel: CancellationException) { throw cancel } catch (_: Exception) {}
        }
    }

    fun chooseVideo(mode: VideoMode, hevc: Boolean) = chooseVideo(mode, if (hevc) VideoCodec.HEVC else VideoCodec.AVC)

    fun chooseVideo(mode: VideoMode, codec: VideoCodec) {
        val peer = session ?: return
        val old = stream ?: return
        if (phase != Phase.Viewing || VideoProfile(mode, codec) !in sharedVideo) return
        if (videoMode == mode && preferred == codec && videoNotice == null) return
        videoMode = mode
        preferred = codec
        videoNotice = null
        restartVideo(peer, old, VideoProfile.candidates(sharedVideo, mode, codec), fallback = false)
    }

    private fun recoverVideo(peer: NativeSession, info: VideoSpec): Boolean {
        if (session !== peer || phase != Phase.Viewing || stream != info || hadPicture || recoveryVideo.isEmpty()) return false
        restartVideo(peer, info, recoveryVideo, fallback = true)
        return true
    }

    private fun restartVideo(peer: NativeSession, old: VideoSpec, plans: List<VideoProfile>, fallback: Boolean) {
        val target = selectedDisplay
        resetPicture()
        work = viewModelScope.launch {
            try {
                peer.stop(old.generation)
                if (session === peer) startStream(peer, target, plans, fallback)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (session === peer) finish(reason(failure), graceful = false)
            }
        }
    }

    private fun loadApps(peer: NativeSession) {
        if (appsLoaded === peer) return
        appsLoaded = peer
        viewModelScope.launch {
            val list = try { peer.apps() } catch (cancel: CancellationException) { throw cancel } catch (_: Exception) { emptyList() }
            val game = if (appSessions) try { peer.appSession() } catch (cancel: CancellationException) { throw cancel } catch (_: Exception) { null } else null
            if (session === peer) { apps = list; hostGame = game }
            for (app in list) {
                val kept = try { peer.gameSettings(app.id) } catch (cancel: CancellationException) { throw cancel } catch (_: Exception) { continue }
                if (session === peer) gameSettings = gameSettings + (app.id to kept)
            }
            // One at a time; a tile shows its colours until its picture arrives.
            for (app in list) {
                if (session !== peer) return@launch
                val bytes = try { peer.artwork(app.id) } catch (cancel: CancellationException) { throw cancel } catch (_: Exception) { null }
                val image = bytes?.let { withContext(Dispatchers.Default) { HostApp.decode(it) } } ?: continue
                if (session === peer) artwork = artwork + (app.id to image)
            }
        }
    }

    /** Asks the host again which game it keeps, for the app grid as it opens. */
    fun refreshGame() {
        val peer = session ?: return
        if (!appSessions) return
        viewModelScope.launch {
            val game = try { peer.appSession() } catch (cancel: CancellationException) { throw cancel } catch (_: Exception) { return@launch }
            if (session === peer) hostGame = game
        }
    }

    /** Quits the kept game. If it is on screen here, the desktop comes back first: leaving the
     *  game hands it to the host to keep, and then it is quit. */
    fun quitGame() {
        val peer = session ?: return
        val game = hostGame ?: return
        if (runningApp == game.id) launch(null)
        val leaving = work
        viewModelScope.launch {
            leaving?.join()
            val after = try { peer.appSession(game.id) } catch (cancel: CancellationException) { throw cancel } catch (_: Exception) { return@launch }
            if (session === peer) hostGame = after
        }
    }

    /** Restart the stream with an app from the host's list, or with the desktop for null. */
    fun launch(app: HostApp?) {
        val peer = session ?: return
        val old = stream ?: return
        if (phase != Phase.Viewing || app?.id == runningApp || (app != null && app !in apps)) return
        wantedApp = app?.id
        useSettings(app?.id)
        restartVideo(peer, old, VideoProfile.candidates(sharedVideo, videoMode, preferred), fallback = false)
    }

    fun selectDisplay(target: HostDisplay) {
        val peer = session ?: return
        val old = stream
        if (phase !in listOf(Phase.Viewing, Phase.ChooseDisplay) || (target == selectedDisplay && runningApp == null) || target !in displays) return
        wantedApp = null
        useSettings(null)
        resetPicture()
        work = viewModelScope.launch {
            try {
                if (old != null) peer.stop(old.generation)
                if (session !== peer) return@launch
                refreshDisplays(peer)
                if (session !== peer) return@launch
                val actual = displays.firstOrNull { it.id == target.id }
                if (actual == null) {
                    waitForDisplay(peer, "That display is no longer shared. Choose another display.")
                } else {
                    try {
                        startStream(peer, actual)
                    } catch (cancel: CancellationException) {
                        throw cancel
                    } catch (failure: Exception) {
                        // The host may hotplug again between ListDisplays and StartDisplay.
                        refreshDisplays(peer)
                        if (displays.none { it.id == actual.id })
                            waitForDisplay(peer, "That display is no longer shared. Choose another display.")
                        else throw failure
                    }
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (session === peer) finish(reason(failure), graceful = false)
            }
        }
    }

    private fun resetPicture() {
        pauseControl()
        playback.detach()
        stopSound()
        surfaceVersion++
        attachedGeneration = 0
        stream = null
        metrics = VideoMetrics()
        liveDelivery = null
        lockMessage = null
        error = null
        phase = Phase.Starting
    }

    private fun watch(peer: NativeSession) {
        if (observedPeer === peer) return
        observedPeer = peer
        viewModelScope.launch {
            while (session === peer) {
                delay(700)
                if (session !== peer) break
                try {
                    if (phase == Phase.Viewing) peer.reportPlayback(metrics.decoded, metrics.errors)
                    val stats = peer.stats()
                    if (session !== peer) break
                    lockMessage = if (phase == Phase.Viewing && !stats.isNull("lock")) stats.getString("lock") else null
                    if (phase == Phase.Viewing) {
                        liveDelivery = stats.optJSONObject("stats")?.let(DeliveryStats::parse)
                        health = stats.optJSONObject("stats")?.optJSONObject("health")?.let(StreamHealth::parse)
                        if (multiViewer && stats.isNull("stop_reason")) followRoom(peer)
                    }
                    if (!stats.isNull("stop_reason")) {
                        if (session === peer) {
                            val detail = stats.getString("stop_reason")
                            if (detail.contains("display layout changed", ignoreCase = true))
                                reconnect(peer, detail, chooseDisplay = true)
                            else if (stats.optBoolean("reconnectable")) reconnect(peer, detail)
                            else finish("Stream ended — $detail", graceful = false, outcome = DiagnosticOutcome.HOST_ENDED)
                        }
                        break
                    }
                    val current = stream
                    if (phase == Phase.Viewing && current != null && attachedGeneration != current.generation &&
                        SystemClock.elapsedRealtime() - surfaceMissingSince > 14_000) {
                        finish("Android could not attach the picture. Reopen the connection.",
                            graceful = true, outcome = DiagnosticOutcome.NO_VIDEO)
                        break
                    }
                    if (phase == Phase.Viewing && current != null && attachedGeneration == current.generation && metrics.presented == 0) {
                        val waited = SystemClock.elapsedRealtime() - attachedAt
                        if (waited > 7_000 && metrics.received > 0 && recoverVideo(peer, current)) continue
                        if (waited > 14_000) {
                            if (session === peer) finish("No picture received. Check sharing and the network, then reconnect.",
                                graceful = true, outcome = DiagnosticOutcome.NO_VIDEO)
                            break
                        }
                    }
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (other: Exception) {
                    if (session === peer) finish(reason(other), graceful = false, outcome = DiagnosticOutcome.CONNECTION)
                    break
                }
            }
        }
    }

    private fun reconnect(old: NativeSession, detail: String, chooseDisplay: Boolean = false) {
        val fingerprint = hostFingerprint
        val endpoint = connectedEndpoint
        if (fingerprint == null || endpoint == null || session !== old) {
            finish("Stream ended — $detail", graceful = false)
            return
        }
        pauseControl()
        files.streamEnded(keep = true)
        old.cancel()
        session = null
        observedPeer = null
        surfaceVersion++
        attachedGeneration = 0
        playback.detach()
        stopSound()
        muted = true
        stream = null
        surface = null
        metrics = VideoMetrics()
        phase = Phase.Reconnecting
        // Back into the same game only if the host kept it: a reconnect never relaunches one.
        val resume = runningApp
        wantedApp = null
        appsLoaded = null
        liveDelivery = null
        work = viewModelScope.launch {
            // About a minute: a KDE host keeps the stream's monitor for 90 s (DESK-1).
            for (wait in listOf(1, 2, 4, 8, 15, 30)) {
                retrySeconds = wait
                delay(wait * 1000L)
                val peer = NativeSession()
                session = peer
                peer.setClipboardForeground(windowFocused)
                try {
                    val welcome = peer.connect(endpoint, Build.MODEL.take(60), dataDir, viewerCaps(), fingerprint)
                    if (session !== peer) return@launch
                    check(welcome.getBoolean("paired")) { "The host no longer trusts this tablet. Connect manually to pair again." }
                    hostName = welcome.getString("host_name")
                    val capabilities = welcome.optJSONObject("capabilities")
                    appSessions = capabilities.hasExtension(21)
                    if (resume != null && appSessions && peer.appSession()?.resumes(resume) == true) wantedApp = resume
                    if (session !== peer) return@launch
                    beginView(peer, capabilities, chooseDisplay && wantedApp == null)
                    return@launch
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (failure: Exception) {
                    if (session !== peer) return@launch
                    val expectedFailure = failure.message.orEmpty()
                    if (phase != Phase.Reconnecting || expectedFailure.contains("identity changed") ||
                        expectedFailure.contains("no longer trusts")) {
                        cancelReconnect(reason(failure), cancelWorker = false)
                        return@launch
                    }
                    peer.close()
                    session = null
                }
            }
            cancelReconnect("The host stayed offline. Connect manually to try again.", cancelWorker = false)
        }
    }

    private fun cancelReconnect(message: String? = null, cancelWorker: Boolean = true) {
        session?.cancel()
        session = null
        if (cancelWorker) work?.cancel()
        error = message
        if (message != null) lastDiagnostic = snapshot(DiagnosticOutcome.from(Phase.Reconnecting, message))
        hostName = null
        hostFingerprint = null
        viewportSpec = null
        phase = Phase.Idle
        retrySeconds = 0
    }

    fun toggleMute() {
        if (phase != Phase.Viewing || stream?.audio != true) return
        muted = !muted
        updateSound()
    }

    private fun stopSound() {
        soundVersion++
        sound.detach()
        audioMetrics = null
        audioIssue = null
    }

    private fun updateSound() {
        stopSound()
        val peer = session ?: return
        val info = stream ?: return
        if (muted || !info.audio || phase != Phase.Viewing) return
        val version = soundVersion
        sound.attach(peer, info, { status ->
            main.post { if (version == soundVersion && session === peer) audioMetrics = status }
        }, { problem ->
            main.post { if (version == soundVersion && session === peer) audioIssue = problem }
        })
    }

    fun chooseQuality(next: Quality) {
        quality = next
        val current = stream ?: return
        val peer = session ?: return
        viewModelScope.launch {
            val mode = activeVideo?.mode ?: VideoMode.STANDARD
            try { peer.setBitrate(current.generation, mode.bitrate(next.kbps)) } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: IllegalStateException) {
                // Session teardown can make an in-flight control obsolete.
            }
        }
    }

    fun refreshPicture() {
        val current = stream ?: return
        val peer = session ?: return
        viewModelScope.launch {
            try { peer.refresh(current.generation) } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: IllegalStateException) { }
        }
    }

    fun surfaceDetached(generation: Long, from: Surface) {
        if (stream?.generation == generation && surface === from) surfaceAttached(generation, null)
    }

    fun surfaceAttached(generation: Long, newSurface: Surface?) {
        if (stream?.generation != generation) return
        if (surface !== newSurface) {
            if (surface != null) {
                pauseControl()
                surfaceVersion++
                playback.detach()
                attachedGeneration = 0
                surfaceMissingSince = SystemClock.elapsedRealtime()
            }
            surface = newSurface
        }
        // surfaceCreated can precede the first valid buffer. A later
        // surfaceChanged may make the same Surface object usable.
        attachIfReady()
    }

    /** The screen's highest refresh rate for the lowest latency, and otherwise one that shows every frame for the same time (GAME-8). */
    private fun askForRate() {
        val output = surface?.takeIf { it.isValid } ?: return
        val fps = stream?.fps ?: return
        if (Build.VERSION.SDK_INT < 30) return
        val screen = getApplication<Application>().getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY) ?: return
        val highest = screen.supportedModes.maxOf { it.refreshRate }
        runCatching {
            output.setFrameRate(if (smooth) fps.toFloat() else highest,
                if (smooth) Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE else Surface.FRAME_RATE_COMPATIBILITY_DEFAULT)
        }
    }

    private fun attachIfReady() {
        val peer = session ?: return
        val info = stream ?: return
        val output = surface ?: return
        if (phase != Phase.Viewing || !output.isValid || attachedGeneration == info.generation) return
        attachedGeneration = info.generation
        val version = ++surfaceVersion
        metrics = VideoMetrics(firstFrameMs = metrics.firstFrameMs)
        attachedAt = SystemClock.elapsedRealtime()
        askForRate()
        playback.attach(peer, info, output, requestedAt, { next ->
            main.post {
                if (session === peer && version == surfaceVersion) {
                    if (next.presented > 0) hadPicture = true
                    val first = listOf(metrics.firstFrameMs, next.firstFrameMs).filter { it >= 0 }.minOrNull() ?: -1
                    metrics = next.copy(firstFrameMs = first)
                }
            }
        }, { detail ->
            main.post {
                if (session === peer && version == surfaceVersion && !recoverVideo(peer, info)) finish(detail, graceful = true)
            }
        })
    }

    fun disconnect() {
        if (phase == Phase.Reconnecting) cancelReconnect()
        else finish(message = null, graceful = phase == Phase.Viewing)
    }

    private fun finish(message: String?, graceful: Boolean, outcome: DiagnosticOutcome? = null) {
        val peer = session ?: return
        lastDiagnostic = snapshot(outcome ?: message?.let { DiagnosticOutcome.from(phase, it) } ?: DiagnosticOutcome.ENDED)
        pauseControl()
        files.streamEnded(keep = false)
        endMicrophone()
        microphoneOffered = false
        useSettings(null)
        gameSettings = emptyMap()
        touchEditing = false
        // Ending the session finishes the recording's file; it moves once the session closed.
        val unsaved = recording
        recordingJob?.cancel()
        recordingJob = null
        recording = null
        session = null
        observedPeer = null
        surfaceVersion++
        attachedGeneration = 0
        playback.detach()
        stopSound()
        muted = true
        val oldStream = stream
        stream = null
        room = null
        if (playsAlong) {
            playsAlong = false
            stopControllers()
        }
        roomMessage = null
        surface = null
        viewportSpec = null
        liveDelivery = null
        pin = null
        error = message
        phase = Phase.Stopping
        if (!graceful) {
            peer.cancel()
            work?.cancel()
        }
        viewModelScope.launch {
            try {
                if (graceful && oldStream != null) peer.stop(oldStream.generation)
            } finally {
                try { peer.close() } finally {
                    if (unsaved != null) {
                        val app = getApplication<Application>()
                        viewModelScope.launch {
                            recordingNote = withContext(Dispatchers.IO) { RecordingStatus.publish(app, unsaved) }
                        }
                    }
                    hostName = null
                    hostFingerprint = null
                    selectedDisplay = null
                    displays = emptyList()
                    apps = emptyList()
                    hostGame = null
                    artwork = emptyMap()
                    runningApp = null
                    wantedApp = null
                    appsLoaded = null
                    phase = Phase.Idle
                }
            }
        }
    }

    private fun snapshot(outcome: DiagnosticOutcome): DiagnosticSnapshot = DiagnosticSnapshot(
        outcome = outcome,
        video = stream,
        playback = if (stream == null) null else metrics,
        delivery = liveDelivery,
        audio = audioMetrics,
        thermal = DiagnosticEnvironment.thermal(getApplication()),
    )

    fun diagnosticReport(): String {
        val report = when (phase) {
            Phase.Idle, Phase.Stopping -> lastDiagnostic
            Phase.Viewing -> snapshot(DiagnosticOutcome.PLAYING)
            else -> snapshot(DiagnosticOutcome.IN_PROGRESS)
        }
        val env = DiagnosticEnvironment.read(getApplication())
        // The core's latest events: places in the source and numbers, no text (UX-4)
        val events = runCatching { JSONObject(RustBindings.support()).getJSONArray("events") }.getOrNull()
        return report.render(env) + List(events?.length() ?: 0) { "\n" + events!!.getString(it) }.joinToString("")
    }

    override fun onCleared() {
        pauseControl()
        discovery.stop()
        session?.cancel()
        session = null
        playback.close()
        sound.close()
    }

    fun takeControl(): Boolean {
        val info = stream ?: return false
        if (!canControl || phase != Phase.Viewing || metrics.presented == 0 || surface?.isValid != true) return false
        controlling = session?.controlGate(info.generation, true) == true
        if (controlling) {
            playsAlong = false
            loadTouchLayout()
            startControllers(info.generation)
        }
        return controlling
    }

    /** Game controllers, forwarded while this viewer controls the host */
    val controllers = RemoteControllers(app)
    private var controllerFeedback: Job? = null

    private fun startControllers(generation: Long) {
        val peer = session ?: return
        val presents = peer.padFeedback(generation)?.optBoolean("dualsense") == true
        controllers.start(presents) { type, fields -> input(generation, type, fields) }
        controllerFeedback?.cancel()
        controllerFeedback = viewModelScope.launch {
            var tick = 0
            while ((controlling || playsAlong) && session === peer && stream?.generation == generation) {
                peer.padFeedback(generation)?.let { controllers.feedback(it, battery = tick % 100 == 0) }
                tick++
                delay(15)
            }
        }
    }

    fun windowFocusChanged(focused: Boolean) {
        if (windowFocused == focused) return
        windowFocused = focused
        focusRevision++
        session?.setClipboardForeground(focused)
        if (!focused) pauseControl()
        playAlong()
    }

    fun exchangeClipboard(sendToHost: Boolean) {
        val peer = session ?: return
        val info = stream ?: return
        if (!windowFocused || phase != Phase.Viewing || clipboardBusy ||
            !(if (sendToHost) canWriteClipboard else canReadClipboard)) return
        pauseControl()
        val manager = getApplication<Application>().getSystemService(ClipboardManager::class.java) ?: return
        if (richClipboard) return exchangeRichClipboard(peer, info, manager, sendToHost)
        val text: String? = if (sendToHost) {
            val value = runCatching { ClipboardText.extract(manager.primaryClip) }.getOrNull()
            if (value == null || !ClipboardText.valid(value)) {
                clipboardStatus = "Copy one plain-text item of at most 64 KiB, then try again."
                return
            }
            value
        } else null
        val focus = focusRevision
        clipboardBusy = true
        clipboardStatus = null
        viewModelScope.launch {
            try {
                val received = peer.clipboard(info.generation, text)
                if (session !== peer || stream?.generation != info.generation || focusRevision != focus || !windowFocused)
                    return@launch
                if (sendToHost) clipboardStatus = "Text sent to the host clipboard."
                else if (received == null) clipboardStatus = "There is no plain text on the host clipboard."
                else if (ClipboardText.valid(received)) {
                    manager.setPrimaryClip(ClipboardText.inbound(received))
                    clipboardStatus = "Host text copied to the tablet clipboard."
                } else clipboardStatus = "The host returned unsupported clipboard text."
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                if (session === peer && stream?.generation == info.generation && focusRevision == focus && windowFocused)
                    clipboardStatus = "Could not exchange clipboard text. Check the host grant and try again."
            } finally {
                clipboardBusy = false
            }
        }
    }

    /** Formatted text and pictures as well as text, each way. */
    private fun exchangeRichClipboard(peer: NativeSession, info: VideoSpec, manager: ClipboardManager, sendToHost: Boolean) {
        val context = getApplication<Application>()
        val outbound = if (sendToHost) {
            runCatching { RichClip.extract(manager.primaryClip, context.contentResolver) }.getOrNull() ?: run {
                clipboardStatus = "Copy text, formatted text or a picture, then try again."
                return
            }
        } else null
        val focus = focusRevision
        clipboardBusy = true
        clipboardStatus = null
        viewModelScope.launch {
            try {
                val received = if (outbound != null) { peer.sendClipboard(info.generation, outbound); null }
                    else peer.copyClipboard(info.generation)
                if (session !== peer || stream?.generation != info.generation || focusRevision != focus || !windowFocused)
                    return@launch
                clipboardStatus = when {
                    outbound != null -> "The ${outbound.kind} was sent to the host clipboard."
                    received == null -> "There is nothing to copy on the host clipboard."
                    else -> {
                        manager.setPrimaryClip(RichClip.inbound(received, context))
                        "The host's ${received.kind} was copied to the tablet clipboard."
                    }
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Exception) {
                if (session === peer && stream?.generation == info.generation && focusRevision == focus && windowFocused)
                    clipboardStatus = error.message?.takeIf { "too large" in it }?.replaceFirstChar(Char::uppercase)
                        ?: "Could not exchange the clipboard. Check the host grant and try again."
            } finally {
                clipboardBusy = false
            }
        }
    }

    suspend fun queryChat(generation: Long, after: Long, text: String? = null): ChatUpdate {
        val peer = session
        check(peer != null && canChat && stream?.generation == generation) { "Chat is unavailable." }
        val reply = peer.chat(generation, after, text)
        check(session === peer && stream?.generation == generation) { "Desktop session changed." }
        return reply
    }

    fun pauseControl() {
        if (!controlling) return
        controlling = false
        stopControllers()
        playAlong()
    }

    fun input(generation: Long, type: String, fields: JSONObject): Boolean =
        (controlling || playsAlong) && stream?.generation == generation &&
            session?.orderedInput(generation, JSONObject().put(type, fields)) == true

    /** Types what makes [new] of [old], typed just before. */
    fun retype(generation: Long, old: String, new: String): Boolean {
        if (!controlling || stream?.generation != generation) return false
        val typed = runCatching { RustBindings.retype(old, new) }.getOrNull() ?: return false
        return typed.isEmpty() || session?.orderedInput(generation, JSONObject().put("Text", typed)) == true
    }

    fun chooseDirectTouch(enabled: Boolean) {
        pauseControl()
        directTouch = enabled && canTouch
    }

    fun chooseActualPixels(enabled: Boolean) {
        pauseControl()
        actualPixels = enabled
        pictureReset++
    }

    private fun reason(failure: Exception): String {
        val message = failure.message ?: "The session could not start."
        return when {
            message.contains("identity changed", ignoreCase = true) -> "Host identity changed. Verify the computer before reconnecting."
            message.contains("timed out", ignoreCase = true) -> "Could not reach the host. Check the address, Wi-Fi, and whether sharing is on."
            message.contains("resolve", ignoreCase = true) || failure is java.net.UnknownHostException ->
                "Could not find that hostname. Check the address or enter its IP."
            else -> message
        }
    }

    private fun viewerCaps(): JSONObject {
        val mode = if (localVideo.any { it.mode == VideoMode.SMOOTH }) VideoMode.SMOOTH else VideoMode.STANDARD
        val codecs = JSONArray()
        // Sharp text is asked for by name; hosts offer it as an extension, not a codec.
        localVideo.filter { it.codec != VideoCodec.SHARP }.map { it.codec.wire }.distinct().forEach { codecs.put(it) }
        return JSONObject().put("codecs", codecs).put("hdr", false)
            .put("max_width", mode.width).put("max_height", mode.height).put("max_fps", mode.fps)
            .put("cursor_metadata", true).put("audio_channels", AudioPlayback.channelsToAsk(getApplication<Application>()))
    }
}
