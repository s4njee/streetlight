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

@RunWith(AndroidJUnit4::class)
class DisplayLayoutPlaybackTest {
    @Test fun isolatedKdeMixedDpiAndAllDisplays() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val args = InstrumentationRegistry.getArguments()
        val host = args.getString("layoutHost")
        val expected = args.getString("layoutName")
        val tag = args.getString("layoutRunTag") ?: "local"
        assumeTrue("Pass the exact name and address of the isolated KDE layout",
            !host.isNullOrBlank() && expected?.startsWith("Streetlight desktop lab ") == true)
        val dir = kotlin.io.path.createTempDirectory(instrumentation.targetContext.cacheDir.toPath(), "kde-layout-").toFile()
        try {
            ActivityScenario.launch(MainActivity::class.java).use { app ->
                app.onActivity {
                    it.viewer.dataDir = dir
                    it.viewer.address = host!!
                    it.viewer.connect()
                }
                var pairing = false
                onPlayback(app) { activity ->
                    val model = activity.viewer
                    model.hostName?.let { assertEquals(expected, it) }
                    if (!pairing && model.pin != null) {
                        pairing = true
                        Log.i(TAG, "LAYOUT_PAIR_PIN $tag ${model.pin}")
                    }
                    model.metrics.presented >= 1
                }
                assertTrue(pairing)
                var portrait: HostDisplay? = null
                var all: HostDisplay? = null
                var previous = 0L
                app.onActivity {
                    val model = it.viewer
                    val offered = model.displays
                    assertEquals(2, offered.count { screen -> screen.rect != null })
                    portrait = offered.single { screen -> screen.rect?.let { rect -> rect.width < rect.height } == true }
                    all = offered.single { screen -> screen.id == null }
                    val video = checkNotNull(model.stream)
                    previous = video.generation
                    val current = checkNotNull(model.selectedDisplay)
                    assertNotEquals(portrait?.id, current.id)
                    assertTrue(video.width > video.height)
                    assertEquals(0, model.metrics.errors)
                    assertFalse(model.controlling)
                    Log.i(TAG, "KDE_WIDE ${video.label} rect=${current.rect}")
                    model.selectDisplay(checkNotNull(portrait))
                }
                onPlayback(app) { it.viewer.stream?.generation?.let { next -> next != previous } == true &&
                    it.viewer.metrics.presented >= 1 }
                app.onActivity {
                    val model = it.viewer
                    val video = checkNotNull(model.stream)
                    assertEquals(portrait?.id, model.selectedDisplay?.id)
                    assertTrue("Rotated screen was not portrait", video.height > video.width)
                    assertEquals(0, model.metrics.errors)
                    assertFalse(model.controlling)
                    Log.i(TAG, "KDE_ROTATED ${video.label} rect=${model.selectedDisplay?.rect}")
                    previous = video.generation
                    model.selectDisplay(checkNotNull(all))
                }
                onPlayback(app) { it.viewer.stream?.generation?.let { next -> next != previous } == true &&
                    it.viewer.metrics.presented >= 1 }
                app.onActivity {
                    val model = it.viewer
                    val video = checkNotNull(model.stream)
                    assertEquals(all, model.selectedDisplay)
                    assertTrue(video.width > video.height)
                    assertFalse(model.displayMask().allows(65535, 0))
                    assertEquals(0, model.metrics.errors)
                    assertFalse(model.controlling)
                    Log.i(TAG, "KDE_ALL ${video.label}")
                    model.disconnect()
                }
            }
        } finally {
            dir.deleteRecursively()
        }
    }

    private fun onPlayback(app: ActivityScenario<MainActivity>, ready: (MainActivity) -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 35_000
        do {
            var done = false
            app.onActivity {
                assertNull(it.viewer.error)
                done = ready(it)
            }
            if (done) return
            SystemClock.sleep(100)
        } while (SystemClock.elapsedRealtime() < deadline)
        throw AssertionError("The isolated KDE host did not present a picture for this layout")
    }

    companion object { const val TAG = "StreetlightLayout" }
}
