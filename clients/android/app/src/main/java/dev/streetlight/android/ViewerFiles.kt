package dev.streetlight.android

import android.content.ContentResolver
import android.net.Uri
import android.provider.OpenableColumns
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File
import java.util.UUID

/** The host's offered file, as the panel shows it. Folders aren't received on Android. */
internal data class FileOffer(val json: String, val name: String, val size: Long, val folder: Boolean) {
    companion object {
        fun parse(json: String): FileOffer {
            val manifest = JSONObject(json).getJSONObject("manifest")
            val contents = manifest.getJSONObject("contents")
            val file = contents.optJSONObject("File")
            val size = file?.optLong("size") ?: contents.optJSONArray("Folder")?.let { entries ->
                (0 until entries.length()).sumOf { entries.getJSONObject(it).optJSONObject("kind")?.optJSONObject("File")?.optLong("size") ?: 0L }
            } ?: 0L
            return FileOffer(json, manifest.getString("name"), size, file == null)
        }
    }
}

/**
 * Files between this device and the host (DESK-4): one at a time, chosen in the session strip or
 * dropped on the stream from another app. Android hands the app documents, not paths, so a file
 * is copied into the app's cache to send, and a received one is copied into the document the
 * user chose. A transfer the connection drops in the middle of waits, and goes on from its last
 * chunk once the viewer has reconnected to the same host.
 */
internal class ViewerFiles(private val cache: File, private val resolver: ContentResolver, private val scope: CoroutineScope) {
    data class Shown(val name: String, val sending: Boolean, val waiting: Boolean = false,
                     val done: Long = 0, val total: Long = 0, val paused: Boolean = false)

    var shown by mutableStateOf<Shown?>(null)
        private set
    var message by mutableStateOf<String?>(null)
        private set
    var offer by mutableStateOf<FileOffer?>(null)
        private set
    var checking by mutableStateOf(false)
        private set
    var canSend by mutableStateOf(false)
        private set
    var canReceive by mutableStateOf(false)
        private set
    val busy get() = job != 0L

    private class Live(val session: NativeSession, val generation: Long, val host: String)

    private var live: Live? = null
    private var keep = false
    private var job = 0L
    private var host: String? = null
    private var running = false
    /** What the job reads or writes in the cache, and where a received file goes. */
    private var staging: File? = null
    private var saveTo: Uri? = null
    private var ticker: Job? = null

    init { scope.launch(Dispatchers.IO) { root().listFiles()?.forEach { it.deleteRecursively() } } }

    fun streamStarted(session: NativeSession, generation: Long, fingerprint: String, send: Boolean, receive: Boolean) {
        live = Live(session, generation, fingerprint)
        canSend = send
        canReceive = receive
        keep = false
        if (job == 0L || running) return
        if (host == fingerprint && shown?.paused == true) run() else drop()
    }

    /** With [keep], the viewer reconnects: a transfer the dropout stopped waits for the next stream. */
    fun streamEnded(keep: Boolean) {
        live = null
        offer = null
        canSend = false
        canReceive = false
        this.keep = keep
        if (!keep && job != 0L) {
            RustBindings.fileJobStop(job)
            if (!running) drop()
        }
    }

    /** Sends the document at [uri]; [release] gives back a drop's permission once it is copied. */
    fun send(uri: Uri, release: () -> Unit = {}) {
        val now = live
        if (now == null || !canSend) return release()
        if (job != 0L) { message = "A transfer is under way. Wait for it, or cancel it first."; return release() }
        message = null
        scope.launch {
            val made = try {
                withContext(Dispatchers.IO) {
                    val name = displayName(uri)
                    val dir = File(root(), UUID.randomUUID().toString()).apply { mkdirs() }
                    val copy = File(dir, name)
                    resolver.openInputStream(uri).use { input ->
                        checkNotNull(input) { "That document can't be opened." }
                        copy.outputStream().use { input.copyTo(it) }
                    }
                    Pair(dir, RustBindings.fileJobSend(copy.absolutePath))
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                message = describe(failure.message)
                return@launch
            } finally { release() }
            if (live !== now || job != 0L) {
                RustBindings.fileJobEnd(0, 0, made.second)
                withContext(Dispatchers.IO) { made.first.deleteRecursively() }
                return@launch
            }
            start(made.second, now.host, made.first, null)
        }
    }

    fun checkOffer() {
        val now = live ?: return
        if (!canReceive || checking) return
        checking = true
        message = null
        scope.launch {
            try {
                val json = now.session.fileOffered(now.generation)
                if (live !== now) return@launch
                offer = json?.let(FileOffer::parse)
                if (json == null) message = "The host isn't offering a file."
                else if (offer?.folder == true) message = "The host offers a folder. Android can receive single files only."
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (live === now) { offer = null; message = describe(failure.message) }
            } finally { checking = false }
        }
    }

    /** Receives the offer last shown into the document [into], which the user just made. */
    fun receive(into: Uri) {
        val now = live ?: return
        val wanted = offer ?: return
        if (job != 0L || wanted.folder) return
        val dir = File(root(), UUID.randomUUID().toString()).apply { mkdirs() }
        val id = try { RustBindings.fileJobReceive(wanted.json, dir.absolutePath) } catch (failure: Exception) {
            dir.deleteRecursively()
            message = describe(failure.message)
            return
        }
        offer = null
        start(id, now.host, dir, into)
    }

    fun cancel() {
        if (job == 0L) return
        RustBindings.fileJobStop(job)
        if (!running) {
            val (ending, now) = job to live
            scope.launch(Dispatchers.IO) { now?.session?.endFileJob(now.generation, ending) ?: RustBindings.fileJobEnd(0, 0, ending) }
            job = 0L
            drop()
            message = "Cancelled the transfer."
        }
    }

    private fun start(id: Long, fingerprint: String, dir: File, into: Uri?) {
        job = id
        host = fingerprint
        staging = dir
        saveTo = into
        val progress = RustBindings.fileJobProgress(id)
        shown = Shown(name = jobName(id), sending = into == null, total = progress[2])
        run()
    }

    private fun jobName(id: Long): String = runCatching { RustBindings.fileJobName(id) }.getOrDefault("the file")

    private fun run() {
        val now = live ?: return
        val id = job
        running = true
        shown = shown?.copy(paused = false)
        ticker?.cancel()
        ticker = scope.launch {
            while (isActive && running && job == id) {
                val (stage, done, total) = RustBindings.fileJobProgress(id).let { Triple(it[0], it[1], it[2]) }
                shown = shown?.copy(waiting = stage == 1L, done = done, total = total)
                delay(200)
            }
        }
        scope.launch {
            val outcome = try {
                if (now.session.runFileJob(now.generation, id)) Outcome.Finished else Outcome.Interrupted
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                Outcome.Failed(failure.message)
            }
            finished(id, outcome)
        }
    }

    private sealed interface Outcome {
        data object Finished : Outcome
        data object Interrupted : Outcome
        data class Failed(val why: String?) : Outcome
    }

    private suspend fun finished(id: Long, outcome: Outcome) {
        if (id != job) return
        running = false
        ticker?.cancel()
        when (outcome) {
            Outcome.Interrupted -> if (keep || live != null) {
                shown = shown?.copy(paused = true)
                // The new stream may already be up.
                if (live?.host == host) run()
            } else {
                drop()
                message = "The connection dropped, so the transfer ended."
            }
            Outcome.Finished -> {
                val name = shown?.name ?: "the file"
                val into = saveTo
                val dir = staging
                message = if (into == null) "Sent $name to the host." else try {
                    withContext(Dispatchers.IO) {
                        val received = File(checkNotNull(dir), name)
                        resolver.openOutputStream(into, "wt").use { output ->
                            checkNotNull(output) { "The chosen document can't be written." }
                            received.inputStream().use { it.copyTo(output) }
                        }
                    }
                    "Saved $name."
                } catch (failure: Exception) {
                    "Received $name but couldn't save it: ${failure.message.orEmpty()}"
                }
                drop()
            }
            is Outcome.Failed -> {
                drop()
                message = describe(outcome.why)
            }
        }
    }

    private fun drop() {
        if (job != 0L && !running) RustBindings.fileJobEnd(0, 0, job)
        job = 0L
        host = null
        shown = null
        saveTo = null
        staging?.let { dir -> scope.launch(Dispatchers.IO) { dir.deleteRecursively() } }
        staging = null
    }

    private fun root() = File(cache, "streetlight-files").apply { mkdirs() }

    private fun displayName(uri: Uri): String {
        val name = resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
            if (cursor.moveToFirst()) cursor.getString(0) else null
        }
        return name?.substringAfterLast('/')?.takeIf { it.isNotBlank() && it != "." && it != ".." } ?: "file"
    }

    companion object {
        /** Why a transfer didn't happen, in words. */
        fun describe(text: String?): String {
            val known = listOf(
                "ApprovalTimedOut" to "The host didn't accept the file in time.",
                "DestinationExists" to "Something with that name is already there.",
                "OfferChanged" to "The host offers something else now. Check again.",
                "SourceChanged" to "The file changed while it was being sent.",
                "Busy" to "The host is busy with another transfer.",
                "TooLarge" to "That's too large: 16 GiB at most.",
                "InvalidManifest" to "That name can't be sent.",
                "Denied" to "This device may not transfer files that way.",
                "NotFound" to "The host no longer has that transfer.",
                "Cancelled" to "Cancelled the transfer.",
                "Io" to "The file couldn't be read or written.",
            )
            return known.firstOrNull { text?.contains(it.first) == true }?.second ?: text ?: "The transfer did not complete."
        }
    }
}
