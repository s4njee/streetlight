package dev.streetlight.android

import android.content.ClipData
import android.content.ClipDescription
import android.content.ContentProvider
import android.content.ContentResolver
import android.content.ContentValues
import android.content.Context
import android.database.Cursor
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.os.PersistableBundle
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileNotFoundException
import java.nio.ByteBuffer

/** One copy on a clipboard, as the host's rich clipboard carries it (DESK-3). */
internal sealed interface RichClip {
    /** What a message calls it. */
    val kind: String

    data class Text(val text: String) : RichClip {
        override val kind get() = "text"
    }

    class Picture(val png: ByteArray) : RichClip {
        override val kind get() = "picture"
        override fun equals(other: Any?) = other is Picture && other.png.contentEquals(png)
        override fun hashCode() = png.contentHashCode()
    }

    data class Formatted(val html: String, val plain: String?) : RichClip {
        override val kind get() = "formatted text"
    }

    companion object {
        const val CAPABILITY = 9
        private const val MAX_IMAGE_BYTES = 32 * 1024 * 1024
        private const val LABEL = "Streetlight host"

        /** The host's copy, as the native bridge frames it, or null for one it can't read. */
        fun decode(framed: ByteArray): RichClip? {
            if (framed.size < 5) return null
            val buffer = ByteBuffer.wrap(framed)
            val kind = buffer.get().toInt()
            val plainLength = buffer.int
            val plain = if (plainLength == -1) null else {
                if (plainLength < 0 || plainLength > buffer.remaining()) return null
                ByteArray(plainLength).also(buffer::get).toString(Charsets.UTF_8)
            }
            val data = ByteArray(buffer.remaining()).also(buffer::get)
            return when (kind) {
                1 -> Text(data.toString(Charsets.UTF_8))
                2 -> Picture(data)
                3 -> Formatted(data.toString(Charsets.UTF_8), plain)
                else -> null
            }
        }

        /** The kind code and data the native bridge sends, with formatted text's plain text. */
        fun encode(clip: RichClip): Triple<Int, ByteArray, String?> = when (clip) {
            is Text -> Triple(1, clip.text.toByteArray(), null)
            is Picture -> Triple(2, clip.png, null)
            is Formatted -> Triple(3, clip.html.toByteArray(), clip.plain)
        }

        /**
         * The richest thing in the first item of the tablet's clip: formatted text with its plain
         * text, a picture as PNG, or plain text. Null for nothing this can send.
         */
        fun extract(clip: ClipData?, resolver: ContentResolver): RichClip? {
            if (clip == null || clip.itemCount == 0) return null
            val item = clip.getItemAt(0)
            val description = clip.description
            val text = item.text?.toString()?.takeIf { it.isNotEmpty() }
            item.htmlText?.takeIf { it.isNotEmpty() }?.let { return Formatted(it, text) }
            val uri = item.uri
            if (uri != null && description.hasMimeType("image/*")) {
                val type = resolver.getType(uri) ?: description.getMimeType(0)
                val bytes = resolver.openInputStream(uri)?.use { stream ->
                    val out = ByteArrayOutputStream()
                    val chunk = ByteArray(64 * 1024)
                    while (true) {
                        val read = stream.read(chunk)
                        if (read < 0) break
                        if (out.size() + read > MAX_IMAGE_BYTES) return null
                        out.write(chunk, 0, read)
                    }
                    out.toByteArray()
                } ?: return null
                return Picture(if (type == "image/png") bytes else png(bytes) ?: return null)
            }
            return text?.let(::Text)
        }

        private fun png(image: ByteArray): ByteArray? {
            val bitmap = BitmapFactory.decodeByteArray(image, 0, image.size) ?: return null
            return ByteArrayOutputStream().also { bitmap.compress(Bitmap.CompressFormat.PNG, 100, it) }.toByteArray()
        }

        /** The host's copy as a clip other apps paste: a picture through [ClipboardPictures]. */
        fun inbound(clip: RichClip, context: Context): ClipData = when (clip) {
            is Text -> ClipboardText.inbound(clip.text)
            is Formatted -> ClipData.newHtmlText(LABEL, clip.plain ?: "", clip.html)
            is Picture -> ClipData.newUri(context.contentResolver, LABEL, ClipboardPictures.store(context, clip.png))
        }.apply {
            // Keep the host's content out of Android's clipboard preview.
            description.extras = PersistableBundle().apply { putBoolean("android.content.extra.IS_SENSITIVE", true) }
        }
    }
}

/**
 * Serves the one picture copied from the host, to whichever app pastes it. The clipboard grants
 * that app read access to it; nothing else can open it.
 */
class ClipboardPictures : ContentProvider() {
    companion object {
        private const val NAME = "host.png"

        internal fun store(context: Context, png: ByteArray): Uri {
            val folder = File(context.cacheDir, "clipboard").apply { mkdirs() }
            // A new name each time, so an app that pasted the last picture doesn't see this one.
            folder.listFiles()?.forEach { it.delete() }
            val file = File(folder, "${System.nanoTime()}-$NAME")
            file.writeBytes(png)
            return Uri.Builder().scheme(ContentResolver.SCHEME_CONTENT)
                .authority("${context.packageName}.clipboard").appendPath(file.name).build()
        }
    }

    override fun onCreate() = true

    override fun getType(uri: Uri) = "image/png"

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (mode != "r") throw SecurityException("The host's picture is read-only.")
        val name = uri.lastPathSegment?.takeIf { it.endsWith(NAME) && '/' !in it }
            ?: throw FileNotFoundException(uri.toString())
        val file = File(File(context!!.cacheDir, "clipboard"), name)
        if (!file.isFile) throw FileNotFoundException(uri.toString())
        return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
    }

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?,
                       sortOrder: String?): Cursor? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?) = 0
}
