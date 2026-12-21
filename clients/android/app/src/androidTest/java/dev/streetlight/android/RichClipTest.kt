package dev.streetlight.android

import android.content.ClipData
import android.content.ClipDescription
import android.graphics.Bitmap
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.ByteArrayOutputStream
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

/** Formatted text and pictures each way (DESK-3), without touching the tablet's clipboard. */
@RunWith(AndroidJUnit4::class)
class RichClipTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Test fun theBridgesFramingReadsBackEachKind() {
        assertEquals(RichClip.Text("hi"), RichClip.decode(byteArrayOf(1, -1, -1, -1, -1, 'h'.code.toByte(), 'i'.code.toByte())))
        assertEquals(RichClip.Formatted("<b>", "b"), RichClip.decode(byteArrayOf(3, 0, 0, 0, 1, 'b'.code.toByte()) + "<b>".toByteArray()))
        assertEquals(RichClip.Picture(byteArrayOf(9)), RichClip.decode(byteArrayOf(2, -1, -1, -1, -1, 9)))
        assertNull("plain text longer than the frame", RichClip.decode(byteArrayOf(3, 0, 0, 0, 9, 1)))
        assertNull(RichClip.decode(byteArrayOf(7, -1, -1, -1, -1)))
        val (kind, data, plain) = RichClip.encode(RichClip.Formatted("<i>x</i>", "x"))
        assertEquals(3, kind)
        assertArrayEquals("<i>x</i>".toByteArray(), data)
        assertEquals("x", plain)
    }

    @Test fun aCopyOnTheTabletGoesAsTheRichestThingInIt() {
        val resolver = context.contentResolver
        assertEquals(RichClip.Formatted("<b>Bold</b>", "Bold"),
            RichClip.extract(ClipData.newHtmlText("", "Bold", "<b>Bold</b>"), resolver))
        assertEquals(RichClip.Text("plain"), RichClip.extract(ClipData.newPlainText("", "plain"), resolver))
        assertNull(RichClip.extract(null, resolver))
    }

    @Test fun theHostsPictureIsServedToTheAppThatPastesIt() {
        val bitmap = Bitmap.createBitmap(3, 2, Bitmap.Config.ARGB_8888).apply { eraseColor(0xffff00ff.toInt()) }
        val png = ByteArrayOutputStream().also { bitmap.compress(Bitmap.CompressFormat.PNG, 100, it) }.toByteArray()
        val clip = RichClip.inbound(RichClip.Picture(png), context)
        assertTrue(clip.description.hasMimeType("image/png"))
        assertEquals("the host's content stays out of the clipboard preview", true,
            clip.description.extras?.getBoolean("android.content.extra.IS_SENSITIVE"))
        val uri = clip.getItemAt(0).uri
        assertEquals("${context.packageName}.clipboard", uri.authority)
        assertEquals(RichClip.Picture(png), RichClip.extract(clip, context.contentResolver))

        val next = RichClip.inbound(RichClip.Picture(png + byteArrayOf()), context).getItemAt(0).uri
        assertNotEquals("each picture gets a name of its own", uri, next)
        assertNull("the last picture is gone", runCatching { context.contentResolver.openInputStream(uri) }.getOrNull())

        val formatted = RichClip.inbound(RichClip.Formatted("<b>x</b>", "x"), context)
        assertTrue(formatted.description.hasMimeType(ClipDescription.MIMETYPE_TEXT_HTML))
        assertEquals("<b>x</b>", formatted.getItemAt(0).htmlText)
    }
}
