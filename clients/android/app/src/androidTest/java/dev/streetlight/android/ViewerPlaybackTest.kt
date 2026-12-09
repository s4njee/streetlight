package dev.streetlight.android

import android.os.SystemClock
import android.util.Log
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.io.File
import java.nio.ByteBuffer

@RunWith(AndroidJUnit4::class)
class ViewerPlaybackTest {
    @Test fun endpointAndAnnexB() {
        for (input in listOf("127.0.0.1", "192.168.50.4:48772", "plasma.local", "::1", "[::1]:48772", "[::1]")) {
            assertEquals(input, Endpoint.parse(input))
        }
        for (input in listOf("", "host:0", "host:65536", "host:bad", "http://hostname", "[::1]aa")) {
            assertTrue(runCatching { Endpoint.parse(input) }.isFailure)
        }
        val encoded = ByteBuffer.wrap(byteArrayOf(0,0,0,1,0x67,1,2,0,0,1,0x68,3,4,0,0,0,1,0x65,5,6))
        val units = AnnexB.units(encoded, VideoCodec.AVC)
        assertEquals(listOf(7, 8, 5), units.map { it.type })
        val sets = AnnexB.Configuration(VideoCodec.AVC)
        assertFalse(sets.update(encoded, units))
        val pps = checkNotNull(sets.codecBuffers())[1]
        assertArrayEquals(byteArrayOf(0,0,0,1,0x68,3,4), ByteArray(pps.remaining()).apply { pps.get(this) })
        val frame = ByteBuffer.allocate(7)
        AnnexB.withoutParameters(encoded, VideoCodec.AVC, units, frame)
        assertArrayEquals(byteArrayOf(0,0,0,1,0x65,5,6), frame.array())
    }

    @Test fun realH264StreamAndPinnedReconnect() {
        val args = InstrumentationRegistry.getArguments()
        val endpoint = args.getString("playbackHost")
        val expected = args.getString("expectedHost")
        assumeTrue("Pass an isolated playbackHost and expectedHost for the visible playback test",
            !endpoint.isNullOrBlank() && (expected?.startsWith("Streetlight desktop lab ") == true ||
                expected?.startsWith("Streetlight Mac ") == true))
        val seconds = args.getString("seconds")?.toIntOrNull()?.coerceIn(8, 900) ?: 300
        val pairingWaitMs = (args.getString("pairingWaitSeconds")?.toIntOrNull()?.coerceIn(15, 280) ?: 70) * 1000L
        val mediaExpected = args.getString("minPresented")?.toIntOrNull() ?: (seconds * 15)
        val scratch = kotlin.io.path.createTempDirectory(
            InstrumentationRegistry.getInstrumentation().targetContext.cacheDir.toPath(), "render-test-",
        ).toFile()
        try {
            ActivityScenario.launch(MainActivity::class.java).use { app ->
                dial(app, endpoint!!, scratch)
                var printedPin = false
                val rendered = waitUntil(app, pairingWaitMs, { p ->
                    if (p.host != null) assertEquals(expected, p.host)
                    assertFalse("View-only smoke test must not arm control", p.controlling)
                    if (p.pin != null && !printedPin) {
                        printedPin = true
                        Log.i(TAG, "PAIR_PIN ${p.pin}")
                    }
                    p.metrics.presented >= 4
                })
                assertTrue("New scratch identity must pair explicitly", printedPin)
                if (expected!!.startsWith("Streetlight desktop lab ")) {
                    assertEquals("1280 × 720 · 30 Hz · H.264", rendered.label)
                } else {
                    val stream = Regex("""(\d+) × (\d+) · 30 Hz · H.264""").matchEntire(rendered.label.orEmpty())
                    assertNotNull("Unexpected Mac stream: ${rendered.label}", stream)
                    assertTrue(stream!!.groupValues[1].toInt() in 64..1280)
                    assertTrue(stream.groupValues[2].toInt() in 64..720)
                }
                Log.i(TAG, "START ${rendered.label} decoder=${rendered.metrics.decoder} first_frame_ms=${rendered.metrics.firstFrameMs}")
                val deadline = SystemClock.elapsedRealtime() + seconds * 1000L
                var last = 0L
                var result = rendered
                while (SystemClock.elapsedRealtime() < deadline) {
                    result = snapshot(app)
                    check(result.phase == ViewerModel.Phase.Viewing && result.error == null && !result.controlling) {
                        result.error ?: "Viewer left playback."
                    }
                    assertEquals(0, result.metrics.errors)
                    val now = SystemClock.elapsedRealtime()
                    if (now - last >= 25_000) {
                        Log.i(TAG, "PROGRESS presented=${result.metrics.presented} decoded=${result.metrics.decoded}")
                        last = now
                    }
                    SystemClock.sleep(450)
                }
                result = snapshot(app)
                assertTrue("Presented only ${result.metrics.presented} frames", result.metrics.presented >= mediaExpected)
                assertEquals(0, result.metrics.errors)
                val fingerprint = checkNotNull(result.fingerprint)
                Log.i(TAG, "COMPLETE seconds=$seconds presented=${result.metrics.presented} decoded=${result.metrics.decoded} errors=0")
                app.onActivity { it.viewer.disconnect() }
                waitUntil(app, 6500) { it.phase == ViewerModel.Phase.Idle }
                dial(app, endpoint, scratch)
                val resumed = waitUntil(app, 12_000) { p ->
                    assertNull("Pinned peer unexpectedly prompted for pairing", p.pin)
                    p.phase == ViewerModel.Phase.Viewing && !p.controlling && p.metrics.presented >= 3
                }
                assertEquals(fingerprint, resumed.fingerprint)
                app.onActivity { it.viewer.disconnect() }
                waitUntil(app, 6500) { it.phase == ViewerModel.Phase.Idle }
                Log.i(TAG, "PINNED_RECONNECT presented=${resumed.metrics.presented}")
            }
        } finally {
            scratch.deleteRecursively()
        }
    }

    private fun dial(app: ActivityScenario<MainActivity>, endpoint: String, directory: File) {
        app.onActivity {
            it.viewer.dataDir = directory
            it.viewer.address = endpoint
            it.viewer.connect()
        }
    }

    private data class Snapshot(
        val phase: ViewerModel.Phase, val host: String?, val pin: String?, val label: String?,
        val fingerprint: String?, val error: String?, val metrics: VideoMetrics, val controlling: Boolean,
    )

    private fun snapshot(app: ActivityScenario<MainActivity>): Snapshot {
        lateinit var snapshot: Snapshot
        app.onActivity {
            val model = it.viewer
            snapshot = Snapshot(model.phase, model.hostName, model.pin, model.stream?.label,
                model.hostFingerprint, model.error, model.metrics, model.controlling)
        }
        return snapshot
    }

    private fun waitUntil(app: ActivityScenario<MainActivity>, timeoutMs: Long, ready: (Snapshot) -> Boolean): Snapshot {
        val deadline = SystemClock.elapsedRealtime() + timeoutMs
        do {
            val state = snapshot(app)
            assertNull(state.error)
            if (ready(state)) return state
            SystemClock.sleep(120)
        } while (SystemClock.elapsedRealtime() < deadline)
        throw AssertionError("Playback did not reach the expected state")
    }

    private companion object { const val TAG = "StreetlightSmoke" }
}
