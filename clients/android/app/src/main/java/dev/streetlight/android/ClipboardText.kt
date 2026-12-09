package dev.streetlight.android

import android.content.ClipData
import android.content.ClipDescription
import android.os.PersistableBundle

internal object ClipboardText {
    const val CAPABILITY = 2
    private const val MAX_BYTES = 64 * 1024

    fun valid(text: String): Boolean =
        text.length <= MAX_BYTES && '\u0000' !in text && text.toByteArray(Charsets.UTF_8).size <= MAX_BYTES

    fun extract(clip: ClipData?): String? {
        if (clip == null || clip.itemCount != 1 || !clip.description.hasMimeType(ClipDescription.MIMETYPE_TEXT_PLAIN)) return null
        val item = clip.getItemAt(0)
        if (item.uri != null || item.intent != null) return null
        return item.text?.toString()
    }

    fun inbound(text: String): ClipData = ClipData.newPlainText("Streetlight host", text).apply {
        // Avoid exposing remote content in Android's clipboard overlay.
        description.extras = PersistableBundle().apply { putBoolean("android.content.extra.IS_SENSITIVE", true) }
    }
}
