package dev.streetlight.android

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
class SessionChatTest {
    @Test fun typedChatRepliesAndTextLimits() {
        assertEquals(ChatUpdate.Closed, ChatUpdate.parse("\"Denied\""))
        assertEquals(ChatUpdate.RateLimited, ChatUpdate.parse("\"RateLimited\""))
        assertEquals(ChatUpdate.Posted, ChatUpdate.parse("""{"Posted":9}"""))
        assertTrue(ChatUpdate.accepts("🌍".repeat(512)))
        assertFalse(ChatUpdate.accepts("🌍".repeat(513)))
        assertTrue(ChatUpdate.accepts("こんにちは\nمرحبا"))
        assertFalse(ChatUpdate.accepts("one\u0000two"))
        assertFalse(ChatUpdate.accepts("\n\t "))
    }

    @Test fun viewOnlyChatAccessRevocationAndFreshSession() = runBlocking {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val args = InstrumentationRegistry.getArguments()
        val address = args.getString("chatFixture")
        val pin = args.getString("chatPin")
        val tag = args.getString("fixtureRunTag")
        assumeTrue(!address.isNullOrBlank() && pin?.matches(Regex("[0-9]{4}")) == true && !tag.isNullOrBlank())
        val scratch = kotlin.io.path.createTempDirectory(instrumentation.targetContext.cacheDir.toPath(), "chat-").toFile()
        try {
            var fingerprint: String? = null
            val modes = listOf("guest-no-chat", "guest-chat", "remembered-chat")
            for ((index, mode) in modes.withIndex()) {
                if (index > 0) delay(5200)
                val peer = NativeSession()
                try {
                    val welcome = peer.connect(address!!, "Android chat $mode", scratch.resolve(mode), capabilities(), fingerprint)
                    assertEquals("Streetlight Android bridge fixture", welcome.getString("host_name"))
                    assertFalse(welcome.getBoolean("paired"))
                    fingerprint = welcome.getString("host_fingerprint")
                    assertTrue(peer.pair(pin!!))
                    val stream = VideoSpec(peer.start(request()))
                    assertFalse(stream.control)
                    assertFalse(stream.clipboardRead)
                    assertFalse(stream.clipboardWrite)
                    assertFalse(peer.setInputEnabled(stream.generation, true))
                    assertEquals(mode != "guest-no-chat", stream.chat)
                    if (!stream.chat) {
                        denied("permission") { peer.chat(stream.generation, 0, null) }
                    } else {
                        if (mode == "guest-chat") assertFalse(stream.audio)
                        val first = (peer.chat(stream.generation, 0, null) as ChatUpdate.Page).lines
                        assertEquals(listOf(ChatLine(1L, true, "Fixture ready\nこんにちは")), first)
                        val posted = "Android fixture says नमस्ते 🌎\nsecond line"
                        assertEquals(ChatUpdate.Posted, peer.chat(stream.generation, 0, posted))
                        val next = (peer.chat(stream.generation, first.last().id, null) as ChatUpdate.Page).lines
                        assertEquals(listOf(ChatLine(2L, false, posted), ChatLine(3L, true, "Fixture received the message.")), next)
                        assertEquals(ChatUpdate.Page(emptyList()), peer.chat(stream.generation, next.last().id, null))
                        denied("2 KiB") { peer.chat(stream.generation, 0, "🌍".repeat(513)) }
                        if (mode == "remembered-chat") {
                            Log.i("StreetlightChat", "FIXTURE_CHAT_REVOKE $tag")
                            delay(700)
                            assertEquals(ChatUpdate.Closed, peer.chat(stream.generation, 0, null))
                            assertEquals(ChatUpdate.Closed, peer.chat(stream.generation, 0, "Should not arrive."))
                            assertTrue(peer.stats().isNull("stop_reason"))
                        }
                    }
                    peer.stop(stream.generation)
                    denied("session changed") { peer.chat(stream.generation, 0, null) }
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
            fail("Chat request unexpectedly succeeded")
        } catch (failure: IllegalStateException) {
            assertTrue(failure.message.orEmpty().contains(fragment, ignoreCase = true))
        }
    }

    private fun capabilities() = JSONObject().put("codecs", JSONArray().put("H264")).put("hdr", false)
        .put("max_width", 1280).put("max_height", 720).put("max_fps", 30).put("audio_channels", 2)

    private fun request() = VideoProfile(VideoMode.STANDARD, VideoCodec.AVC).request(5_000)
}
