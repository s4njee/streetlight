package dev.streetlight.android

import android.os.SystemClock

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.io.File

@RunWith(AndroidJUnit4::class)
class BridgeTest {
    private val registry = InstrumentationRegistry.getInstrumentation()
    private val args = InstrumentationRegistry.getArguments()

    @Test fun deviceReadiness() {
        val facts = DeviceFacts.read()
        assertEquals(1, RustBindings.abiVersion())
        assertTrue(RustBindings.randomPin().matches(Regex("[0-9]{4}")))
        assertTrue(facts.any { it.first == "Hardware H.264" && it.second != "Could not query" })
        facts.forEach { (name, value) -> println("ANDROID_FACT $name = $value") }
    }

    @Test fun pairingNegotiationMediaInputAndStop() = runBlocking {
        val host = fixtureHost()
        withTimeout(26_000) {
            val dir = scratch()
            val session = NativeSession()
            val fingerprint: String
            try {
                val welcome = session.connect(host, "Android bridge test", dir, caps())
                assertEquals("Streetlight Android bridge fixture", welcome.getString("host_name"))
                assertFalse(welcome.getBoolean("paired"))
                fingerprint = welcome.getString("host_fingerprint")
                waitForPairWindow()
                assertTrue(session.pair(args.getString("pin")!!))
                val info = session.start(request())
                val generation = info.getLong("generation")
                assertEquals("H264", info.getString("codec"))
                assertEquals(1280, info.getInt("width"))
                assertEquals(720, info.getInt("height"))
                assertEquals(30, info.getInt("fps"))
                assertEquals(2, info.getInt("audio_channels"))
                assertFalse(info.has("key"))
                assertFalse(info.has("token"))
                val video = session.reader(generation)
                val audio = session.reader(generation, audio = true)
                val frame = awaitPacket(video)
                assertTrue(frame.keyframeOrLost)
                assertEquals(320 * 1024, frame.bytes.remaining())
                assertEquals(0x65, frame.bytes[4].toInt())
                assertEquals(3, awaitPacket(audio).bytes.remaining())
                assertTrue(session.stats().getJSONObject("stats").getInt("video_frames_delivered") > 0)
                assertTrue(session.refresh(generation))
                val key = JSONObject("""{"Key":{"code":30,"down":true}}""")
                assertFalse(session.sendInput(generation, key))
                assertTrue(session.setInputEnabled(generation, true))
                assertTrue(session.sendInput(generation, key))
                assertTrue(session.sendInput(generation, JSONObject("""{"Key":{"code":30,"down":false}}""")))
                // Let the reliable input stream deliver the two fixture events
                // before the independent control stream stops the session.
                delay(175)
                session.stop(generation)
                session.stop(generation)
                assertNull(video.poll())
                assertFalse(session.sendInput(generation, key))
                val next = session.start(request()).getLong("generation")
                assertNotEquals(generation, next)
                assertNull(video.poll())
                assertFalse(session.sendInput(next, key))
                awaitPacket(session.reader(next))
                session.stop(next)
            } finally {
                session.close()
                session.close()
            }
            val reconnect = NativeSession()
            try {
                assertTrue(reconnect.connect(host, "Android bridge test", dir, caps(), fingerprint).getBoolean("paired"))
            } finally {
                reconnect.close()
                dir.deleteRecursively()
            }
        }
    }

    @Test fun deniedInputAndCancelledPairAreSafe() = runBlocking {
        val host = fixtureHost()
        withTimeout(20_000) {
            val dir = scratch()
            val session = NativeSession()
            try {
                assertFalse(session.connect(host, "Android bridge view-only", dir, caps()).getBoolean("paired"))
                waitForPairWindow()
                assertTrue(session.pair(args.getString("pin")!!))
                val info = session.start(request())
                assertFalse(info.getJSONObject("permissions").getBoolean("control"))
                val token = info.getLong("generation")
                assertFalse(session.setInputEnabled(token, true))
                assertFalse(session.sendInput(token, JSONObject("""{"Key":{"code":30,"down":true}}""")))
                session.stop(token)
            } finally {
                session.close()
                dir.deleteRecursively()
            }
            val blocked = NativeSession()
            val blockedDir = scratch()
            try {
                assertFalse(blocked.connect(host, "Android bridge cancel", blockedDir, caps()).getBoolean("paired"))
                waitForPairWindow()
                assertNull(withTimeoutOrNull(650) { blocked.pair(args.getString("pin")!!) })
                // A shutdown waits for native cleanup, not the host pairing timeout.
                withTimeout(2300) { blocked.close() }
                assertTrue(runCatching { blocked.stats() }.exceptionOrNull() is IllegalStateException)
            } finally {
                blocked.close()
                blockedDir.deleteRecursively()
            }
        }
    }

    // The shared host applies the same per-address throttle in this fixture
    // as in production. Space test identities instead of bypassing the rule.
    private suspend fun waitForPairWindow() {
        val remaining = lastPairAttempt + 5_200 - SystemClock.elapsedRealtime()
        if (remaining > 0) delay(remaining)
        lastPairAttempt = SystemClock.elapsedRealtime()
    }

    private companion object { var lastPairAttempt = -5_200L }

    private fun fixtureHost(): String {
        val host = args.getString("fixtureHost")
        assumeTrue("Pass fixtureHost and pin for the network smoke tests",
            !host.isNullOrBlank() && args.getString("pin")?.matches(Regex("[0-9]{4}")) == true)
        return host!!
    }

    private fun scratch(): File = kotlin.io.path.createTempDirectory(registry.targetContext.cacheDir.toPath(), "bridge-test-").toFile()
    private fun caps() = JSONObject().put("codecs", JSONArray().put("H264")).put("hdr", false)
        .put("max_width", 1920).put("max_height", 1080).put("max_fps", 60)
        .put("cursor_metadata", false).put("audio_channels", 2)
    private fun request() = JSONObject("""{"display":{"width":1280,"height":720,"fps":30,"scale":1.0,"virtual_display":false},"codec":"H264","color":"Sdr709","bitrate_kbps":5000,"fec_percent":10,"max_shard_bytes":1200,"pace_mbps":200,"app":null}""")

    private suspend fun awaitPacket(reader: NativeSession.Reader): NativeSession.Packet = withTimeout(7000) {
        var packet = reader.poll()
        while (packet == null) {
            delay(18)
            packet = reader.poll()
        }
        packet
    }
}
