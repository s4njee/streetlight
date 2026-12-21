package dev.streetlight.android

import android.os.Build
import android.app.UiAutomation
import android.content.res.Configuration
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import android.view.accessibility.AccessibilityNodeInfo
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import androidx.lifecycle.Lifecycle
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.nio.ByteBuffer

@RunWith(AndroidJUnit4::class)
class CodecPlaybackTest {
    @Test fun decoderProfilePriorityAndHevcConfiguration() {
        val avc = VideoProfile(VideoMode.STANDARD, VideoCodec.AVC)
        val hevc = VideoProfile(VideoMode.STANDARD, VideoCodec.HEVC)
        val smooth = VideoProfile(VideoMode.SMOOTH, VideoCodec.HEVC)
        assertEquals(listOf(avc), VideoProfile.candidates(setOf(avc), VideoMode.STANDARD, true))
        assertEquals(listOf(hevc, avc), VideoProfile.candidates(setOf(avc, hevc, smooth), VideoMode.STANDARD, true))
        assertEquals(listOf(smooth, avc), VideoProfile.candidates(setOf(avc, hevc, smooth), VideoMode.SMOOTH, true))
        assertEquals(listOf(smooth, hevc), VideoProfile.candidates(setOf(hevc, smooth), VideoMode.SMOOTH, true))
        // Sharp text (DESK-5) first where it plays, then H.264; never asked for where it doesn't.
        val sharp = VideoProfile(VideoMode.STANDARD, VideoCodec.SHARP)
        assertEquals(listOf(sharp, avc), VideoProfile.candidates(setOf(avc, hevc, sharp), VideoMode.STANDARD, VideoCodec.SHARP))
        assertEquals(listOf(avc), VideoProfile.candidates(setOf(avc, hevc), VideoMode.STANDARD, VideoCodec.SHARP))
        assertEquals(VideoCodec.SHARP, VideoCodec.fromWire("H264444"))
        assertEquals("H264444", sharp.request(8000).getString("codec"))
        assertEquals(12_000, smooth.request(8_000).getInt("bitrate_kbps"))
        assertFalse(smooth.request(8_000).getJSONObject("display").getBoolean("virtual_display"))

        val vps = byteArrayOf(0, 0, 0, 1, 0x40, 1, 4)
        val sps = byteArrayOf(0, 0, 0, 1, 0x42, 1, 5)
        val pps = byteArrayOf(0, 0, 0, 1, 0x44, 1, 6)
        val idr = byteArrayOf(0, 0, 0, 1, 0x26, 1, 7)
        val input = ByteBuffer.wrap(vps + sps + pps + idr)
        val items = AnnexB.units(input, VideoCodec.HEVC)
        assertEquals(listOf(32, 33, 34, 19), items.map { it.type })
        assertTrue(AnnexB.hasRandomAccess(VideoCodec.HEVC, items))
        val config = AnnexB.Configuration(VideoCodec.HEVC)
        assertNull(config.codecBuffers())
        assertFalse(config.update(input, items))
        val csd = checkNotNull(config.codecBuffers()).single()
        assertArrayEquals(vps + sps + pps, ByteArray(csd.remaining()).apply { csd.get(this) })
        val picture = ByteBuffer.allocate(idr.size)
        AnnexB.withoutParameters(input, VideoCodec.HEVC, items, picture)
        assertArrayEquals(idr, picture.array())
        val replacement = ByteBuffer.wrap(byteArrayOf(0, 0, 0, 1, 0x42, 1, 11))
        assertTrue(config.update(replacement, AnnexB.units(replacement, VideoCodec.HEVC)))
        assertTrue(AnnexB.units(ByteBuffer.wrap(byteArrayOf(0, 0, 1, 0x42)), VideoCodec.HEVC).isEmpty())
    }

    @Test fun tabletNegotiatesVideoAndRecoversOnSamePinnedConnection() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val args = InstrumentationRegistry.getArguments()
        val host = args.getString("videoFixtureHost")
        val variant = args.getString("videoFixtureVariant") ?: "positive"
        val runTag = args.getString("fixtureRunTag") ?: "local"
        val duration = args.getString("videoSeconds")?.toIntOrNull()?.coerceIn(3, 1800) ?: 12
        val minFps = args.getString("videoMinFps")?.toDoubleOrNull() ?: 55.0
        assumeTrue("Pass an isolated videoFixtureHost and a known variant", !host.isNullOrBlank() &&
            variant in listOf("positive", "broken", "impaired", "reconnect", "lifecycle"))
        val dir = kotlin.io.path.createTempDirectory(instrumentation.targetContext.cacheDir.toPath(), "codec-fixture-").toFile()
        val power = instrumentation.targetContext.getSystemService(PowerManager::class.java)
        try {
            ActivityScenario.launch(MainActivity::class.java).use { app ->
                app.onActivity {
                    it.viewer.dataDir = dir
                    it.viewer.address = host!!
                    it.viewer.connect()
                }
                var pairLogged = false
                val first = waitFor(app) { view ->
                    view.host?.let { assertEquals("Streetlight Android bridge fixture", it) }
                    if (view.pin != null && !pairLogged) {
                        pairLogged = true
                        Log.i(TAG, "FIXTURE_PAIR_PIN $runTag ${view.pin}")
                    }
                    view.metrics.presented >= 3
                }
                check(pairLogged)
                assertEquals(VideoCodec.AVC, first.spec?.codec)
                val identity = checkNotNull(first.identity)
                assertFalse(first.controlling)
                Log.i(TAG, "BASELINE ${first.spec?.label} decoder=${first.metrics.decoder} model=${Build.MODEL} api=${Build.VERSION.SDK_INT}")
                app.onActivity {
                    assertTrue("Test device must advertise HEVC Main at 720p30", it.viewer.canChooseHevc)
                    it.viewer.chooseVideo(VideoMode.STANDARD, true)
                }
                if (variant == "broken") {
                    val hevc = waitFor(app) { it.spec?.codec == VideoCodec.HEVC && it.metrics.received >= 4 }
                    assertEquals(0, hevc.metrics.presented)
                    val fallback = waitFor(app) { it.spec?.codec == VideoCodec.AVC &&
                        it.spec.generation != first.spec?.generation && it.metrics.presented >= 3 }
                    assertTrue(fallback.notice.orEmpty().contains("H.264"))
                    assertEquals(identity, fallback.identity)
                    assertNull(fallback.pin)
                    assertFalse(fallback.controlling)
                    assertEquals(0, fallback.metrics.errors)
                    Log.i(TAG, "FALLBACK bad_generation=${hevc.spec?.generation} good_generation=${fallback.spec?.generation} decoder=${fallback.metrics.decoder}")
                } else {
                    val hevc = waitFor(app) { it.spec?.codec == VideoCodec.HEVC && it.metrics.presented >= 15 }
                    assertEquals(1280, hevc.spec?.width)
                    assertEquals(720, hevc.spec?.height)
                    assertEquals(0, hevc.metrics.errors)
                    assertEquals(identity, hevc.identity)
                    assertFalse(hevc.controlling)
                    Log.i(TAG, "HEVC_720 ${hevc.spec?.label} decoder=${hevc.metrics.decoder} first_ms=${hevc.metrics.firstFrameMs}")
                    if (variant == "lifecycle") {
                        checkActivityLifecycle(app, hevc, identity, runTag)
                        return@use
                    } else if (variant == "reconnect") {
                        val interruptedAt = SystemClock.elapsedRealtime()
                        Log.i(TAG, "FIXTURE_FAULT_NOW $runTag")
                        val interrupted = waitFor(app) { it.phase == ViewerModel.Phase.Reconnecting }
                        assertFalse(interrupted.controlling)
                        val restored = waitFor(app) { sample ->
                            assertNull("Automatic reconnect prompted for a new PIN", sample.pin)
                            sample.spec?.codec == VideoCodec.HEVC &&
                                sample.spec.generation != hevc.spec?.generation && sample.metrics.presented >= 3
                        }
                        assertEquals(identity, restored.identity)
                        assertEquals(0, restored.metrics.errors)
                        assertFalse(restored.controlling)
                        Log.i(TAG, "RECONNECT_RESULT elapsed_ms=${SystemClock.elapsedRealtime() - interruptedAt} " +
                            "presented=${restored.metrics.presented} view_only=true")
                    } else if (variant == "impaired") {
                        val clean = waitFor(app) { it.delivery?.delivered?.let { count -> count >= 35 } == true }
                        val before = checkNotNull(clean.delivery)
                        Log.i(TAG, "FIXTURE_FAULT_NOW $runTag")
                        val recovered = waitFor(app) { sample ->
                            val delivery = sample.delivery ?: return@waitFor false
                            sample.spec == clean.spec && sample.metrics.errors == 0 &&
                                delivery.lost > before.lost && delivery.longestGapMs >= 450 &&
                                !delivery.waitingForKeyframe && sample.metrics.presented >= clean.metrics.presented + 20
                        }
                        val delivery = checkNotNull(recovered.delivery)
                        assertEquals(identity, recovered.identity)
                        assertFalse(recovered.controlling)
                        assertTrue("Transport gap exceeded the recovery target: $delivery", delivery.longestGapMs < 3000)
                        SystemClock.sleep(1700)
                        val after = snapshot(app)
                        assertEquals(clean.spec, after.spec)
                        assertNull(after.error)
                        assertEquals(0, after.metrics.errors)
                        assertTrue(after.metrics.presented > recovered.metrics.presented)
                        Log.i(TAG, "LOSS_RESULT lost_total=${delivery.lost} gap_ms=${delivery.longestGapMs} " +
                            "recovery_ms=${delivery.longestRecoveryMs} delivered=${delivery.delivered} " +
                            "presented=${recovered.metrics.presented} errors=${recovered.metrics.errors}")
                    } else {
                        var smooth = false
                        app.onActivity {
                            smooth = it.viewer.canChooseSmooth
                            if (smooth) it.viewer.chooseVideoMode(VideoMode.SMOOTH)
                        }
                        if (!smooth) {
                            Log.i(TAG, "SMOOTH_UNSUPPORTED no advertised hardware 1080p60 mode")
                            app.onActivity { it.viewer.disconnect() }
                            waitFor(app) { it.phase == ViewerModel.Phase.Idle }
                            return@use
                        }
                        val started = waitFor(app) { it.spec?.let { spec ->
                            spec.codec == VideoCodec.HEVC && spec.width == 1920 && spec.height == 1080 && spec.fps == 60
                        } == true && it.metrics.presented >= 30 }
                        Log.i(TAG, "SMOOTH_START ${started.spec?.label} decoder=${started.metrics.decoder} first_ms=${started.metrics.firstFrameMs}")
                        val begin = SystemClock.elapsedRealtime()
                        var lastReport = begin
                        var maxThermal = power?.currentThermalStatus ?: -1
                        var final = started
                        while (SystemClock.elapsedRealtime() - begin < duration * 1000L) {
                            SystemClock.sleep(250)
                            final = snapshot(app)
                            assertEquals(started.spec, final.spec)
                            assertEquals(identity, final.identity)
                            assertFalse(final.controlling)
                            assertNull(final.error)
                            assertEquals(0, final.metrics.errors)
                            maxThermal = maxOf(maxThermal, power?.currentThermalStatus ?: -1)
                            val now = SystemClock.elapsedRealtime()
                            if (now - lastReport >= 25_000) {
                                lastReport = now
                                Log.i(TAG, "SMOOTH_PROGRESS seconds=${(now - begin) / 1000} presented=${final.metrics.presented} thermal=${power?.currentThermalStatus}")
                            }
                        }
                        val elapsed = (SystemClock.elapsedRealtime() - begin) / 1000.0
                        val count = final.metrics.presented - started.metrics.presented
                        val rate = count / elapsed
                        Log.i(TAG, "SMOOTH_RESULT seconds=$elapsed received=${final.metrics.received} decoded=${final.metrics.decoded} " +
                            "presented=${final.metrics.presented} average_fps=$rate errors=${final.metrics.errors} max_thermal=$maxThermal")
                        assertTrue("Expected at least $minFps fps during the sample, got $rate", rate >= minFps)
                    }
                }
                app.onActivity { it.viewer.disconnect() }
                waitFor(app) { it.phase == ViewerModel.Phase.Idle }
            }
        } finally {
            dir.deleteRecursively()
        }
    }

    private fun checkActivityLifecycle(
        app: ActivityScenario<MainActivity>, original: Snapshot, identity: String, runTag: String,
    ) {
        val ui = InstrumentationRegistry.getInstrumentation().uiAutomation
        clickPanelAction(ui, "Picture")
        clickPanelAction(ui, "Full screen")
        waitFor(app) { !it.statusBarVisible }
        clickPanelAction(ui, "Controls")
        clickPanelAction(ui, "Take control")
        waitFor(app) { it.controlling }
        clickPanelAction(ui, "Exit full screen")
        waitFor(app) { !it.controlling }
        waitFor(app) { it.statusBarVisible }
        Log.i(TAG, "FULLSCREEN_RESULT controls_reachable=true view_only_after_exit=true")
        val rotation = if (original.orientation == Configuration.ORIENTATION_LANDSCAPE)
            UiAutomation.ROTATION_FREEZE_0 else UiAutomation.ROTATION_FREEZE_90
        try {
            assertTrue("Android did not accept the requested test rotation", ui.setRotation(rotation))
            val rotated = waitFor(app) { sample ->
                sample.orientation != original.orientation && sample.spec == original.spec && sample.metrics.presented >= 3
            }
            assertEquals(0, rotated.metrics.errors)
            assertFalse(rotated.controlling)
            Log.i(TAG, "ROTATION_RESULT orientation=${rotated.orientation} generation=${rotated.spec?.generation}")
        } finally {
            ui.setRotation(UiAutomation.ROTATION_UNFREEZE)
        }
        waitFor(app) { it.metrics.presented >= 3 }
        app.moveToState(Lifecycle.State.CREATED)
        app.moveToState(Lifecycle.State.RESUMED)
        val home = waitFor(app) { it.phase == ViewerModel.Phase.Idle }
        assertNull(home.spec)
        assertFalse(home.controlling)
        app.onActivity { it.viewer.connect() }
        val resumed = waitFor(app) { sample ->
            assertNull("A foreground reconnect should not prompt for a new PIN", sample.pin)
            sample.spec?.codec == VideoCodec.AVC && sample.metrics.presented >= 3
        }
        assertEquals(identity, resumed.identity)
        assertNotEquals(original.spec?.generation, resumed.spec?.generation)
        assertFalse(resumed.controlling)
        Log.i(TAG, "BACKGROUND_RESULT resumed_generation=${resumed.spec?.generation} view_only=true")

        Log.i(TAG, "FIXTURE_STOP_NOW $runTag")
        val stopped = waitFor(app, allowError = true) { it.phase == ViewerModel.Phase.Idle }
        assertNull(stopped.spec)
        assertTrue(stopped.error.orEmpty().contains("synthetic host stopped sharing"))
        app.onActivity { assertTrue(it.viewer.diagnosticReport().contains("The host ended the stream")) }
        Log.i(TAG, "HOST_STOP_RESULT phase=${stopped.phase}")
    }

    private fun clickPanelAction(ui: UiAutomation, label: String) {
        fun click(node: AccessibilityNodeInfo, parentButton: AccessibilityNodeInfo?): Boolean {
            val button = if (node.isClickable) node else parentButton
            if (node.isVisibleToUser && (node.text?.toString() == label || node.contentDescription?.toString() == label)
                && button?.performAction(AccessibilityNodeInfo.ACTION_CLICK) == true) return true
            for (i in 0 until node.childCount) {
                if (node.getChild(i)?.let { click(it, button) } == true) return true
            }
            return false
        }
        val deadline = SystemClock.elapsedRealtime() + 5000
        do {
            val root = ui.rootInActiveWindow
            if (root != null && click(root, null)) return
            SystemClock.sleep(100)
        } while (SystemClock.elapsedRealtime() < deadline)
        throw AssertionError("Viewer action was not accessible: $label")
    }

    private data class Snapshot(
        val phase: ViewerModel.Phase, val spec: VideoSpec?, val metrics: VideoMetrics,
        val host: String?, val identity: String?, val pin: String?, val error: String?,
        val notice: String?, val controlling: Boolean, val delivery: DeliveryStats?, val orientation: Int,
        val statusBarVisible: Boolean,
    )

    private fun snapshot(app: ActivityScenario<MainActivity>): Snapshot {
        lateinit var result: Snapshot
        app.onActivity {
            val m = it.viewer
            result = Snapshot(m.phase, m.stream, m.metrics, m.hostName, m.hostFingerprint,
                m.pin, m.error, m.videoNotice, m.controlling, m.videoDelivery(), it.resources.configuration.orientation,
                ViewCompat.getRootWindowInsets(it.window.decorView)?.isVisible(WindowInsetsCompat.Type.statusBars()) ?: true)
        }
        return result
    }

    private fun waitFor(app: ActivityScenario<MainActivity>, allowError: Boolean = false, ready: (Snapshot) -> Boolean): Snapshot {
        val deadline = SystemClock.elapsedRealtime() + 25_000
        var result: Snapshot
        do {
            result = snapshot(app)
            if (!allowError) assertNull(result.error)
            if (ready(result)) return result
            SystemClock.sleep(100)
        } while (SystemClock.elapsedRealtime() < deadline)
        throw AssertionError("Codec fixture did not reach the expected playback state (${result.phase}, ${result.spec?.label}, " +
            "frames ${result.metrics.presented}, status bar visible ${result.statusBarVisible}, controlling ${result.controlling}).")
    }

    private companion object { const val TAG = "StreetlightCodec" }
}
