package dev.streetlight.android

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicBoolean

/** JNI has no references back into the Android Activity or its views. */
internal object RustBindings {
    init { System.loadLibrary("streetlight_android") }

    external fun abiVersion(): Int
    external fun create(): Long
    external fun connect(handle: Long, host: String, name: String, directory: String, caps: String, expected: String?): String
    external fun randomPin(): String
    external fun retype(old: String, new: String): String
    external fun pair(handle: Long, pin: String): Boolean
    external fun start(handle: Long, request: String, target: String?): String
    external fun privacyScreen(handle: Long, mode: Int)
    external fun trackpad(handle: Long): String
    external fun displays(handle: Long): String
    external fun apps(handle: Long): String
    external fun artwork(handle: Long, id: String): ByteArray?
    external fun appSession(handle: Long, quit: String?): String
    external fun smooth(handle: Long, smooth: Boolean)
    external fun pointer(handle: Long, out: IntArray): Boolean
    external fun pointerImage(handle: Long, shape: Int): ByteArray?
    external fun touchLayout(handle: Long, app: String, layout: String?): String
    external fun touchNew(layout: String): Long
    external fun touchFree(pad: Long)
    external fun touchResize(pad: Long, width: Float, height: Float)
    external fun touchFinger(pad: Long, finger: Long, phase: Int, x: Float, y: Float): Boolean
    external fun touchTurned(pad: Long, x: Float, y: Float, z: Float, turns: Int)
    external fun touchClear(pad: Long)
    external fun touchSpot(pad: Long, index: Int): FloatArray?
    external fun touchState(pad: Long): IntArray
    external fun touchInput(handle: Long, generation: Long, pad: Long, id: Int): Boolean
    external fun gameSettings(handle: Long, app: String, settings: String?): String
    external fun stats(handle: Long): String
    external fun support(): String
    external fun acceptInvitation(link: String, name: String, directory: String): String
    external fun reportPlayback(handle: Long, decoded: Long, errors: Long)
    external fun poll(handle: Long, generation: Long, out: ByteBuffer, audio: Boolean): Int
    external fun pollPcm(handle: Long, generation: Long, out: ByteBuffer): Int
    external fun inputEnabled(handle: Long, generation: Long, enabled: Boolean): Boolean
    external fun input(handle: Long, generation: Long, event: String): Boolean
    external fun clipboard(handle: Long, generation: Long, text: String?): String?
    external fun clipboardReadRich(handle: Long, generation: Long): ByteArray?
    external fun clipboardWriteRich(handle: Long, generation: Long, kind: Int, data: ByteArray, plain: String?)
    external fun chat(handle: Long, generation: Long, after: Long, text: String?): String
    external fun refresh(handle: Long, generation: Long): Boolean
    external fun stop(handle: Long, generation: Long)
    external fun resize(handle: Long, generation: Long, width: Int, height: Int): String
    // More than one viewer (DESK-6)
    external fun watch(handle: Long, request: String, fullChroma: Boolean): String
    external fun viewers(handle: Long, generation: Long): String
    external fun followViewers(handle: Long): String
    external fun askControl(handle: Long): String
    external fun answerViewer(handle: Long, id: Long, allow: Boolean): String
    external fun giveControl(handle: Long, id: Long): String
    external fun askToPlay(handle: Long): String
    external fun letPlay(handle: Long, id: Long, play: Boolean): String
    external fun supportsMicrophone(handle: Long): Boolean
    external fun setMicrophone(handle: Long, on: Boolean): Boolean
    external fun pushMicrophone(handle: Long, pcm: FloatArray, count: Int): Boolean
    external fun recordStart(handle: Long, path: String): Boolean
    external fun recordStop(handle: Long): String?
    external fun recordStatus(handle: Long): String?
    external fun recordingNotice(handle: Long): Boolean
    external fun close(handle: Long)
    external fun setBitrate(handle: Long, generation: Long, kbps: Int): Boolean
    external fun padFeedback(handle: Long, generation: Long): String
    external fun fileOffered(handle: Long, generation: Long): String?
    external fun fileJobSend(path: String): Long
    external fun fileJobReceive(offer: String, directory: String): Long
    external fun fileJobRun(handle: Long, generation: Long, job: Long): Boolean
    external fun fileJobProgress(job: Long): LongArray
    external fun fileJobName(job: Long): String
    external fun fileJobStop(job: Long)
    external fun fileJobEnd(handle: Long, generation: Long, job: Long)
    external fun profiles(directory: String): String
    external fun editProfile(directory: String, fingerprint: String, alias: String, endpoint: String): Boolean
    external fun wakeProfile(directory: String, fingerprint: String, name: String): String
    external fun testNetwork(directory: String, fingerprint: String, name: String): String
    external fun forgetProfile(directory: String, fingerprint: String): Boolean
}

internal class NativeSession {
    private val handle = AtomicLong(RustBindings.create().also { check(it != 0L) })
    // Hold / invalidate the generation together with Kotlin start/stop publication.
    private val generation = AtomicLong(0)
    private val clipboardForeground = AtomicBoolean(false)
    private val stateLock = Any()
    private val closed = CompletableDeferred<Unit>()

    suspend fun connect(host: String, name: String, dataDir: File, capabilities: JSONObject, expected: String? = null): JSONObject =
        operation { JSONObject(RustBindings.connect(it, host, name, dataDir.absolutePath, capabilities.toString(), expected)) }

    suspend fun pair(pin: String): Boolean = operation { RustBindings.pair(it, pin) }

    /** DESK-8, for the next streams; one that can't have it fails to start. */
    suspend fun privacyScreen(mode: PrivacyScreen) = operation { RustBindings.privacyScreen(it, mode.ordinal) }

    suspend fun start(request: JSONObject, target: String? = null): JSONObject = operation { currentHandle ->
        val info = JSONObject(RustBindings.start(currentHandle, request.toString(), target))
        synchronized(stateLock) {
            check(handle.get() == currentHandle) { "Session closed" }
            generation.set(info.getLong("generation"))
        }
        info
    }

    /** Input with no picture (DESK-14): its generation, and whether the host types any text. */
    suspend fun trackpad(): JSONObject = operation { currentHandle ->
        val info = JSONObject(RustBindings.trackpad(currentHandle))
        synchronized(stateLock) {
            check(handle.get() == currentHandle) { "Session closed" }
            generation.set(info.getLong("generation"))
        }
        info
    }

    /**
     * Gives stream [thisGeneration]'s own monitor a new size, its windows staying on it. The same
     * generation goes on, at the size the host could give: the old one if not this.
     */
    suspend fun resize(thisGeneration: Long, width: Int, height: Int): JSONObject =
        operation { JSONObject(RustBindings.resize(it, thisGeneration, width, height)) }

    /**
     * Asks the viewer in control to let this device watch, and waits for its answer (up to a
     * minute). The host takes only [request]'s network settings: the picture is the stream's.
     */
    suspend fun watch(request: JSONObject, fullChroma: Boolean): JSONObject = operation { currentHandle ->
        val info = JSONObject(RustBindings.watch(currentHandle, request.toString(), fullChroma))
        synchronized(stateLock) {
            check(handle.get() == currentHandle) { "Session closed" }
            generation.set(info.getLong("generation"))
        }
        info
    }

    /** The room as the host last said, with the stream's size and this device's permissions now */
    suspend fun viewers(thisGeneration: Long): JSONObject =
        operation(cancelSessionOnCancellation = false) { JSONObject(RustBindings.viewers(it, thisGeneration)) }
    /** Others can ask this device to watch only while it follows the room. */
    suspend fun followViewers(): ViewerRoom = operation(cancelSessionOnCancellation = false) { ViewerRoom.parse(RustBindings.followViewers(it)) }
    suspend fun askControl(): ViewerRoom = operation(cancelSessionOnCancellation = false) { ViewerRoom.parse(RustBindings.askControl(it)) }
    suspend fun answerViewer(id: Long, allow: Boolean): ViewerRoom =
        operation(cancelSessionOnCancellation = false) { ViewerRoom.parse(RustBindings.answerViewer(it, id, allow)) }
    suspend fun askToPlay(): ViewerRoom = operation(cancelSessionOnCancellation = false) { ViewerRoom.parse(RustBindings.askToPlay(it)) }
    suspend fun letPlay(id: Long, play: Boolean): ViewerRoom =
        operation(cancelSessionOnCancellation = false) { ViewerRoom.parse(RustBindings.letPlay(it, id, play)) }
    suspend fun giveControl(id: Long): ViewerRoom = operation(cancelSessionOnCancellation = false) { ViewerRoom.parse(RustBindings.giveControl(it, id)) }

    /** This device's microphone on the PC (GAME-10); record only once it's on */
    suspend fun supportsMicrophone(): Boolean = operation(cancelSessionOnCancellation = false) { RustBindings.supportsMicrophone(it) }
    suspend fun setMicrophone(on: Boolean): Boolean = operation(cancelSessionOnCancellation = false) { RustBindings.setMicrophone(it, on) }
    /** Mono sound at 48 kHz; false once the host no longer takes it. For the recording's own thread */
    fun pushMicrophone(pcm: FloatArray, count: Int): Boolean =
        handle.get().let { it != 0L && runCatching { RustBindings.pushMicrophone(it, pcm, count) }.getOrDefault(false) }

    /** Saves the stream into [path] from its next keyframe (DESK-15); the host shows it when [recordingNotice]. */
    suspend fun recordStart(path: String): Boolean = operation(cancelSessionOnCancellation = false) { RustBindings.recordStart(it, path) }
    suspend fun recordStop(): RecordingStatus? = operation(cancelSessionOnCancellation = false) { RustBindings.recordStop(it)?.let(RecordingStatus::parse) }
    /** The recording as it goes; null when there is none, as after the stream ended */
    suspend fun recordStatus(): RecordingStatus? = operation(cancelSessionOnCancellation = false) { RustBindings.recordStatus(it)?.let(RecordingStatus::parse) }
    suspend fun recordingNotice(): Boolean = operation(cancelSessionOnCancellation = false) { RustBindings.recordingNotice(it) }

    /** Pictures the decoder has given and those it couldn't, for the statistics (UX-3) */
    suspend fun reportPlayback(decoded: Int, errors: Int) = operation { RustBindings.reportPlayback(it, decoded.toLong(), errors.toLong()) }
    suspend fun stats(): JSONObject = operation { JSONObject(RustBindings.stats(it)) }
    suspend fun displays(): JSONObject = operation { JSONObject(RustBindings.displays(it)) }
    suspend fun apps(): List<HostApp> = operation { HostApp.launchable(RustBindings.apps(it)) }
    suspend fun artwork(id: String): ByteArray? = operation { RustBindings.artwork(it, id) }
    /** The game the host keeps running; with [quit], quits that app first. */
    suspend fun appSession(quit: String? = null): HostGame? = operation { HostGame.parse(RustBindings.appSession(it, quit)) }

    /** Frames show as evenly as they were captured, rather than as soon as they can (GAME-8) */
    suspend fun smooth(on: Boolean) = operation { RustBindings.smooth(it, on) }

    /** Fills [out] with the host's pointer now (GAME-7); false without one */
    fun pointer(token: Long, out: IntArray): Boolean {
        val owner = handle.get()
        return owner != 0L && isCurrent(token) && runCatching { RustBindings.pointer(owner, out) }.getOrDefault(false)
    }

    fun pointerImage(shape: Int): ByteArray? {
        val owner = handle.get()
        return if (owner == 0L) null else runCatching { RustBindings.pointerImage(owner, shape) }.getOrNull()
    }

    /** Where a game has its on-screen controls (GAME-6); [layout] replaces it first */
    suspend fun touchLayout(app: String, layout: String? = null): TouchLayout =
        operation { TouchLayout.parse(RustBindings.touchLayout(it, app, layout)) }

    fun touchInput(token: Long, pad: Long, id: Int): Boolean {
        val owner = handle.get()
        return owner != 0L && isCurrent(token) && runCatching { RustBindings.touchInput(owner, token, pad, id) }.getOrDefault(false)
    }

    /** This device's settings for one of the host's games (GAME-12); [settings] replaces them first */
    suspend fun gameSettings(app: String, settings: GameSettings? = null): GameSettings =
        operation { GameSettings.parse(RustBindings.gameSettings(it, app, settings?.json())) }

    suspend fun stop(thisGeneration: Long) {
        val owned = synchronized(stateLock) {
            if (thisGeneration == 0L || !generation.compareAndSet(thisGeneration, 0)) return
            handle.get()
        }
        if (owned != 0L) operation(owned) { RustBindings.stop(it, thisGeneration) }
    }

    /** Input requires both the current stream token and an explicit native grant. */
    suspend fun setInputEnabled(thisGeneration: Long, enabled: Boolean): Boolean =
        operation { isCurrent(thisGeneration) && RustBindings.inputEnabled(it, thisGeneration, enabled) }

    suspend fun sendInput(thisGeneration: Long, event: JSONObject): Boolean =
        operation { isCurrent(thisGeneration) && RustBindings.input(it, thisGeneration, event.toString()) }

    fun setClipboardForeground(focused: Boolean) { clipboardForeground.set(focused) }

    suspend fun clipboard(token: Long, text: String?): String? = operation { owner ->
        check(clipboardForeground.get() && isCurrent(token)) { "Clipboard is only available in the foreground." }
        RustBindings.clipboard(owner, token, text)
    }

    /** The host's clipboard as formatted text, a picture or text; null when it has nothing to copy. */
    suspend fun copyClipboard(token: Long): RichClip? = operation { owner ->
        check(clipboardForeground.get() && isCurrent(token)) { "Clipboard is only available in the foreground." }
        RustBindings.clipboardReadRich(owner, token)?.let { RichClip.decode(it) ?: error("The host sent a clipboard this viewer can't read.") }
    }

    suspend fun sendClipboard(token: Long, clip: RichClip) = operation { owner ->
        check(clipboardForeground.get() && isCurrent(token)) { "Clipboard is only available in the foreground." }
        val (kind, data, plain) = RichClip.encode(clip)
        RustBindings.clipboardWriteRich(owner, token, kind, data, plain)
    }

    suspend fun chat(token: Long, after: Long, text: String?): ChatUpdate =
        operation(cancelSessionOnCancellation = false) { owner ->
            check(isCurrent(token)) { "Desktop session changed." }
            ChatUpdate.parse(RustBindings.chat(owner, token, after, text))
        }

    /** The host's offered file as JSON, or null when it offers none (DESK-4). */
    suspend fun fileOffered(token: Long): String? = operation(cancelSessionOnCancellation = false) { owner ->
        check(isCurrent(token)) { "Desktop session changed." }
        RustBindings.fileOffered(owner, token)
    }

    /**
     * Runs or resumes a file job on stream [token], blocking a worker until it ends: true when it
     * finished, false when the connection dropped. Throws when it failed or was stopped.
     */
    suspend fun runFileJob(token: Long, job: Long): Boolean = operation(cancelSessionOnCancellation = false) { owner ->
        check(isCurrent(token)) { "Desktop session changed." }
        RustBindings.fileJobRun(owner, token, job)
    }

    /** Ends a job that isn't running, on the host too while stream [token] is live. */
    fun endFileJob(token: Long, job: Long) {
        RustBindings.fileJobEnd(handle.get(), token, job)
    }

    // The input gate only takes a native state lock and queues local events.
    // Keep ordering at the Android event source instead of racing executor jobs.
    fun controlGate(token: Long, on: Boolean): Boolean {
        val owner = handle.get()
        return owner != 0L && isCurrent(token) &&
            runCatching { RustBindings.inputEnabled(owner, token, on) }.getOrDefault(false)
    }

    fun orderedInput(token: Long, event: JSONObject): Boolean {
        val owner = handle.get()
        return owner != 0L && isCurrent(token) &&
            runCatching { RustBindings.input(owner, token, event.toString()) }.getOrDefault(false)
    }

    /** Whether the host presents DualSense controllers, and the rumble and light bars it sent since the last call. */
    fun padFeedback(token: Long): JSONObject? {
        val owner = handle.get()
        if (owner == 0L || !isCurrent(token)) return null
        return runCatching { JSONObject(RustBindings.padFeedback(owner, token)) }.getOrNull()
    }

    suspend fun refresh(thisGeneration: Long): Boolean =
        operation { isCurrent(thisGeneration) && RustBindings.refresh(it, thisGeneration) }

    suspend fun setBitrate(token: Long, kbps: Int): Boolean =
        operation { isCurrent(token) && RustBindings.setBitrate(it, token, kbps) }

    fun requestFrameFromDecodeWorker(token: Long): Boolean {
        val owned = handle.get()
        if (owned == 0L || !isCurrent(token)) return false
        return runCatching { RustBindings.refresh(owned, token) }.getOrDefault(false)
    }

    fun cancel() {
        val owned = synchronized(stateLock) {
            generation.set(0)
            handle.getAndSet(0)
        }
        if (owned != 0L) workers.execute {
            try {
                RustBindings.close(owned)
                closed.complete(Unit)
            } catch (failure: Throwable) {
                closed.completeExceptionally(failure)
            }
        }
    }

    suspend fun close() {
        cancel()
        withContext(NonCancellable) { closed.await() }
    }

    private fun isCurrent(token: Long): Boolean = token != 0L && token == generation.get() && handle.get() != 0L

    private suspend fun <T> operation(
        owned: Long = handle.get(), cancelSessionOnCancellation: Boolean = true, run: (Long) -> T,
    ): T = suspendCancellableCoroutine { continuation ->
        if (owned == 0L) {
            continuation.resumeWith(Result.failure(IllegalStateException("Session closed")))
            return@suspendCancellableCoroutine
        }
        // A close runs on a separate worker, so it can interrupt a blocked pair/start.
        if (cancelSessionOnCancellation) continuation.invokeOnCancellation { cancel() }
        workers.execute {
            if (continuation.isActive) {
                continuation.resumeWith(runCatching { run(owned) })
            }
        }
    }

    fun reader(streamGeneration: Long, audio: Boolean = false): Reader = Reader(streamGeneration, audio)

    internal data class Packet(val bytes: ByteBuffer, val keyframeOrLost: Boolean, val frameNumber: Long, val receiveUs: Long, val waitUs: Long)

    /** Single consumer. Packet bytes are valid only until the next poll on this reader. */
    internal inner class Reader(private val token: Long, private val audio: Boolean) {
        private var buffer = ByteBuffer.allocateDirect(if (audio) 8 * 1024 else 256 * 1024).order(ByteOrder.LITTLE_ENDIAN)

        fun poll(): Packet? {
            if (!isCurrent(token)) return null
            val owned = handle.get()
            var written = RustBindings.poll(owned, token, buffer, audio)
            if (written == RESIZE) {
                val bytes = buffer.getLong(0)
                check(bytes in 1..MAX_PACKET_BYTES.toLong()) { "Invalid native packet size" }
                buffer = ByteBuffer.allocateDirect(HEADER + bytes.toInt()).order(ByteOrder.LITTLE_ENDIAN)
                written = RustBindings.poll(owned, token, buffer, audio)
            }
            if (written <= 0 || !isCurrent(token)) return null
            check(written == HEADER + buffer.getLong(0).toInt() && written <= buffer.capacity())
            val payload = buffer.asReadOnlyBuffer()
            payload.position(HEADER)
            payload.limit(written)
            return Packet(payload.slice(), buffer.getLong(8) != 0L, buffer.getLong(16), buffer.getLong(24), buffer.getLong(32))
        }
    }

    data class Pcm(val bytes: ByteBuffer, val peak: Int, val concealed: Boolean)

    fun pcmReader(token: Long) = PcmReader(token)

    /** Single-consumer PCM buffer, valid until the next read. */
    internal inner class PcmReader(private val token: Long) {
        // 5 ms of 7.1 at 16 bits, and the header
        private val buffer = ByteBuffer.allocateDirect(4096).order(ByteOrder.LITTLE_ENDIAN)

        fun read(): Pcm? {
            if (!isCurrent(token)) return null
            val count = RustBindings.pollPcm(handle.get(), token, buffer)
            if (count <= 0 || !isCurrent(token)) return null
            check(count == HEADER + buffer.getLong(0).toInt() && count <= buffer.capacity())
            val bytes = buffer.asReadOnlyBuffer()
            bytes.position(HEADER)
            bytes.limit(count)
            return Pcm(bytes.slice(), buffer.getLong(16).toInt(), buffer.getLong(8) != 0L)
        }
    }

    private companion object {
        val workers = Executors.newCachedThreadPool()
        const val HEADER = 40
        const val MAX_PACKET_BYTES = 8 * 1024 * 1024
        const val RESIZE = -2
    }
}
