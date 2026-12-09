package dev.streetlight.android

import android.content.ClipData
import android.net.Uri
import android.util.Log
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class ClipboardTest {
    @Test fun androidClipboardIsPlainTextAndByteBounded() {
        val unicode = "こんにちは 🌍\nمرحبا\n"
        val data = ClipboardText.inbound(unicode)
        assertEquals(unicode, ClipboardText.extract(data))
        assertTrue(data.description.extras!!.getBoolean("android.content.extra.IS_SENSITIVE"))
        val uri = ClipData.newRawUri("source", Uri.parse("content://fixture/1"))
        assertNull(ClipboardText.extract(uri))
        val multiple = ClipData.newPlainText("multi", unicode).apply { addItem(ClipData.Item("another")) }
        assertNull(ClipboardText.extract(multiple))
        assertTrue(ClipboardText.valid("🌍".repeat(16_384)))
        assertFalse(ClipboardText.valid("🌍".repeat(16_385)))
        assertFalse(ClipboardText.valid("not\u0000plain"))
    }

    @Test fun grantsAreIndependentAndLive() = runBlocking {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val args = InstrumentationRegistry.getArguments()
        val host = args.getString("clipboardFixture")
        val pin = args.getString("clipboardPin")
        val tag = args.getString("fixtureRunTag")
        assumeTrue(!host.isNullOrBlank() && pin?.matches(Regex("[0-9]{4}")) == true && !tag.isNullOrBlank())
        val scratch = kotlin.io.path.createTempDirectory(instrumentation.targetContext.cacheDir.toPath(), "clipboard-").toFile()
        val scopes = listOf("read-only", "write-only", "view-only")
        try {
            var hostFingerprint: String? = null
            for ((index, name) in scopes.withIndex()) {
                if (index > 0) delay(5200) // The real pairing limiter is shared by source address.
                val peer = NativeSession()
                try {
                    val welcome = peer.connect(host!!, "Android clipboard $name", scratch.resolve(name), capabilities(), hostFingerprint)
                    assertEquals("Streetlight Android bridge fixture", welcome.getString("host_name"))
                    assertFalse(welcome.getBoolean("paired"))
                    hostFingerprint = welcome.getString("host_fingerprint")
                    assertTrue(peer.pair(pin!!))
                    val info = VideoSpec(peer.start(request()))
                    assertFalse(info.control)
                    assertEquals(name != "write-only", info.clipboardRead)
                    assertEquals(name != "read-only", info.clipboardWrite)
                    denied("foreground") { peer.clipboard(info.generation, null) }
                    peer.setClipboardForeground(true)
                    when (name) {
                        "read-only" -> {
                            assertEquals("Fixture clipboard\nこんにちは 🌍\n", peer.clipboard(info.generation, null))
                            denied("permission") { peer.clipboard(info.generation, "not authorized") }
                        }
                        "write-only" -> {
                            denied("permission") { peer.clipboard(info.generation, null) }
                            denied("64 KiB") { peer.clipboard(info.generation, "🌍".repeat(16_385)) }
                            assertNull(peer.clipboard(info.generation, "नमस्ते 🌎\nsecond line\n"))
                        }
                        else -> {
                            assertEquals("नमस्ते 🌎\nsecond line\n", peer.clipboard(info.generation, null))
                            Log.i("StreetlightClipboard", "FIXTURE_CLIPBOARD_REVOKE $tag")
                            delay(650)
                            denied("permission") { peer.clipboard(info.generation, null) }
                            denied("permission") { peer.clipboard(info.generation, "not authorized") }
                            assertTrue(peer.stats().isNull("stop_reason"))
                        }
                    }
                    peer.stop(info.generation)
                    denied("foreground") { peer.clipboard(info.generation, null) }
                } finally {
                    peer.close()
                }
            }
        } finally {
            scratch.deleteRecursively()
        }
    }

    private suspend fun denied(fragment: String, action: suspend () -> Unit) {
        try {
            action()
            fail("Clipboard request unexpectedly succeeded")
        } catch (failure: IllegalStateException) {
            assertTrue(failure.message.orEmpty().contains(fragment, ignoreCase = true))
        }
    }

    private fun capabilities() = JSONObject().put("codecs", JSONArray().put("H264")).put("hdr", false)
        .put("max_width", 1280).put("max_height", 720).put("max_fps", 30).put("audio_channels", 2)

    private fun request() = VideoProfile(VideoMode.STANDARD, VideoCodec.AVC).request(5_000)
}
