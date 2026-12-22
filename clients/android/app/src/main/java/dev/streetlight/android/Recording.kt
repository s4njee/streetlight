package dev.streetlight.android

import android.content.ContentValues
import android.content.Context
import android.os.Environment
import android.provider.MediaStore
import org.json.JSONObject
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * A recording of the stream on this device (DESK-15), as the core reports it: the host's video
 * and sound saved as they arrive, in Matroska files. [files]: the files so far, the one being
 * written last; another starts when the stream changes size. [error]: why it stopped saving,
 * such as a full disk; the files so far stay.
 */
internal data class RecordingStatus(val seconds: Double, val bytes: Long, val files: List<String>, val error: String?) {
    /** The red mark's text: "● REC 1:05" */
    val mark: String get() = seconds.toInt().let { "● REC %d:%02d".format(Locale.ROOT, it / 60, it % 60) }

    companion object {
        val STARTING = RecordingStatus(0.0, 0, emptyList(), null)
        /** Where finished files go, in the shared Movies folder */
        const val FOLDER = "Movies/Streetlight"

        fun parse(json: String): RecordingStatus = JSONObject(json).let { o ->
            val files = o.optJSONArray("files")
            RecordingStatus(o.optDouble("seconds", 0.0), o.optLong("bytes"),
                (0 until (files?.length() ?: 0)).map { files!!.getString(it) },
                o.optString("error").takeIf { !o.isNull("error") && it.isNotEmpty() })
        }

        /** "Streetlight <host> 2026-12-21 18.30.12.mkv" */
        fun fileName(host: String, at: Date = Date()): String =
            "Streetlight ${host.replace('/', '-').replace(':', '-')} ${SimpleDateFormat("yyyy-MM-dd HH.mm.ss", Locale.ROOT).format(at)}.mkv"

        /** The app's own folder the core writes into while it records */
        fun workFolder(context: Context): File =
            (context.getExternalFilesDir(Environment.DIRECTORY_MOVIES) ?: File(context.filesDir, "recordings")).also { it.mkdirs() }

        /**
         * Moves finished files into the shared Movies/Streetlight folder, where the gallery and
         * other apps find them, and says what it saved. A file it can't move stays in the app's
         * folder. Blocking: call off the main thread.
         */
        fun publish(context: Context, done: RecordingStatus): String {
            val moved = done.files.map(::File).filter { it.length() > 0 }.count { file ->
                runCatching {
                    val values = ContentValues().apply {
                        put(MediaStore.Video.Media.DISPLAY_NAME, file.name)
                        put(MediaStore.Video.Media.MIME_TYPE, "video/x-matroska")
                        put(MediaStore.Video.Media.RELATIVE_PATH, FOLDER)
                        put(MediaStore.Video.Media.IS_PENDING, 1)
                    }
                    val resolver = context.contentResolver
                    val uri = checkNotNull(resolver.insert(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, values)) { "no Movies folder" }
                    try {
                        checkNotNull(resolver.openOutputStream(uri)) { "can't write ${file.name}" }.use { out -> file.inputStream().use { it.copyTo(out) } }
                        resolver.update(uri, ContentValues().apply { put(MediaStore.Video.Media.IS_PENDING, 0) }, null, null)
                    } catch (failure: Exception) {
                        resolver.delete(uri, null, null)
                        throw failure
                    }
                    file.delete()
                }.isSuccess
            }
            val left = done.files.size - moved
            val what = when {
                done.files.isEmpty() -> "Nothing was recorded: no keyframe came."
                left > 0 -> "Saved ${done.files.size} files; $left stayed in the app's folder."
                done.files.size == 1 -> "Saved ${File(done.files[0]).name} in $FOLDER."
                else -> "Saved ${done.files.size} files in $FOLDER."
            }
            return done.error?.let { "Recording stopped: $it. $what" } ?: what
        }
    }
}
