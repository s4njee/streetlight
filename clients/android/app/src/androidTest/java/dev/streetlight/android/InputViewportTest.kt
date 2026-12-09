package dev.streetlight.android

import android.os.SystemClock
import android.util.Log
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.EditorInfo
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class InputViewportTest {
    @Test fun fitActualZoomAndDisplayGaps() {
        val geometry = RemoteGeometry(1280, 720)
        geometry.resize(1280, 960)
        assertEquals(VideoRect(0, 120, 1280, 720), geometry.rect())
        assertNull(geometry.wire(Point(0f, 119f)))
        assertEquals(0 to 0, geometry.wire(Point(0f, 120f)))
        assertEquals(65535 to 65535, geometry.wire(Point(1279f, 839f)))
        geometry.resize(800, 600)
        geometry.reset(true)
        assertEquals(VideoRect(-240, -60, 1280, 720), geometry.rect())
        val center = geometry.center()
        val old = geometry.wire(center)
        geometry.zoom(2f, center, 0f, 0f)
        val zoomed = geometry.wire(center)
        assertTrue(kotlin.math.abs(old!!.first - zoomed!!.first) < 40)
        assertTrue(kotlin.math.abs(old.second - zoomed.second) < 40)
        geometry.pan(100_000f, -100_000f)
        val r = geometry.rect()
        assertEquals(0, r.left)
        assertEquals(600, r.bottom)
        val mask = DisplayMask(listOf(DesktopRect(-640.0, 0.0, 640.0, 480.0), DesktopRect(0.0, 240.0, 640.0, 480.0)))
        assertTrue(mask.allows(0, 0))
        assertTrue(mask.allows(65535, 65535))
        assertFalse(mask.allows(0, 65535))
        assertFalse(mask.allows(65535, 0))
        assertEquals(listOf(RemoteKeys.Stroke(30, true), RemoteKeys.Stroke(2, true)), RemoteKeys.text("A!"))
        assertNull(RemoteKeys.text("aλ"))
    }

    @Test fun tabletViewportUsesExplicitControlAndReleasesOnBlur() {
        val args = InstrumentationRegistry.getArguments()
        val endpoint = args.getString("syntheticInputHost")
        val runTag = args.getString("fixtureRunTag") ?: "local"
        assumeTrue("Pass syntheticInputHost for the inert logging fixture", !endpoint.isNullOrBlank())
        val dir = kotlin.io.path.createTempDirectory(
            InstrumentationRegistry.getInstrumentation().targetContext.cacheDir.toPath(), "input-fixture-",
        ).toFile()
        try {
            ActivityScenario.launch(MainActivity::class.java).use { app ->
                app.onActivity {
                    it.viewer.dataDir = dir
                    it.viewer.address = endpoint!!
                    it.viewer.connect()
                }
                var requestedPin = false
                waitFor(app) { activity ->
                    val model = activity.viewer
                    model.hostName?.let { assertEquals("Streetlight Android bridge fixture", it) }
                    if (model.pin != null && !requestedPin) {
                        requestedPin = true
                        Log.i(TAG, "FIXTURE_PAIR_PIN $runTag ${model.pin}")
                    }
                    model.metrics.presented >= 2
                }
                var dragStart = 0L
                app.onActivity { activity ->
                    val m = activity.viewer
                    val v = viewport(activity)
                    assertTrue(requestedPin)
                    assertTrue(m.canControl)
                    assertFalse(m.controlling)
                    tap(v)
                    assertFalse(m.controlling)
                    assertTrue(m.takeControl())
                    v.sync()
                    tap(v)
                    twoFinger(v, false)
                    twoFinger(v, true)
                    v.toggleModifier(RemoteKeys.CTRL)
                    v.shortcut(46)
                    dragStart = SystemClock.uptimeMillis()
                    dispatch(v, dragStart, dragStart, MotionEvent.ACTION_DOWN, v.width / 2f to v.height / 2f)
                }
                SystemClock.sleep(android.view.ViewConfiguration.getLongPressTimeout() + 90L)
                app.onActivity { activity ->
                    val m = activity.viewer
                    val v = viewport(activity)
                    val end = (v.width / 2f + 75) to (v.height / 2f)
                    dispatch(v, dragStart, SystemClock.uptimeMillis(), MotionEvent.ACTION_MOVE, end)
                    dispatch(v, dragStart, SystemClock.uptimeMillis(), MotionEvent.ACTION_UP, end)
                    v.showKeyboard()
                    val ime = checkNotNull(v.onCreateInputConnection(EditorInfo()))
                    assertTrue(ime.commitText("hi!", 1))
                    assertTrue(ime.deleteSurroundingText(1, 0))
                    assertTrue(ime.performEditorAction(EditorInfo.IME_ACTION_DONE))
                    assertTrue(v.onKeyDown(KeyEvent.KEYCODE_SHIFT_LEFT, KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_SHIFT_LEFT)))
                    activity.onWindowFocusChanged(false)
                    assertFalse(m.controlling)
                    tap(v)
                    v.sync()
                    m.chooseDirectTouch(true)
                    assertTrue(m.directTouch)
                    assertTrue(m.takeControl())
                    v.sync()
                    tap(v)
                }
                // Input and Stop use different QUIC streams. Give the packet
                // logger time to observe the live input before ending its generation.
                SystemClock.sleep(400)
                app.onActivity {
                    val m = it.viewer
                    m.selectDisplay(m.displays.single { it.id == "temporary" })
                    assertFalse(m.controlling)
                }
                waitFor(app) { it.viewer.phase == ViewerModel.Phase.ChooseDisplay }
                app.onActivity {
                    val m = it.viewer
                    assertNull(m.stream)
                    assertFalse(m.controlling)
                    assertNull(m.selectedDisplay)
                    assertTrue(m.displays.none { it.id == "temporary" })
                    assertTrue(m.error.orEmpty().contains("no longer shared"))
                    m.selectDisplay(m.displays.single { it.id == null })
                }
                waitFor(app) { it.viewer.selectedDisplay?.label == "All displays" && it.viewer.metrics.presented >= 2 }
                var generation = 0L
                app.onActivity {
                    val m = it.viewer
                    assertFalse(m.canTouch)
                    assertFalse(m.controlling)
                    assertTrue(m.takeControl())
                    generation = checkNotNull(m.stream).generation
                    val viewport = viewport(it)
                    viewport.sync()
                    // A click in the upper-right gap of the compound picture is suppressed.
                    tap(viewport, viewport.width * .78f, viewport.height / 2f - .24f *
                        minOf(viewport.width * 720f / 1280, viewport.height.toFloat()))
                }
                app.recreate()
                waitFor(app) { it.viewer.metrics.presented >= 2 }
                app.onActivity {
                    assertEquals(generation, it.viewer.stream?.generation)
                    assertFalse(it.viewer.controlling)
                }
                SystemClock.sleep(400)
                app.onActivity { it.viewer.disconnect() }
                waitFor(app) { it.viewer.phase == ViewerModel.Phase.Idle }
            }
        } finally {
            dir.deleteRecursively()
        }
    }

    private fun viewport(activity: MainActivity): RemoteViewport {
        fun find(view: View): RemoteViewport? {
            if (view is RemoteViewport) return view
            if (view is ViewGroup) repeat(view.childCount) { find(view.getChildAt(it))?.let { return it } }
            return null
        }
        return checkNotNull(find(activity.window.decorView))
    }

    private fun tap(view: RemoteViewport, x: Float = view.width / 2f, y: Float = view.height / 2f) {
        val time = SystemClock.uptimeMillis()
        dispatch(view, time, time, MotionEvent.ACTION_DOWN, x to y)
        dispatch(view, time, time + 30, MotionEvent.ACTION_UP, x to y)
    }

    private fun twoFinger(view: RemoteViewport, scroll: Boolean) {
        val t = SystemClock.uptimeMillis()
        val x = view.width / 2f
        val y = view.height / 2f
        val a = x - 60
        val b = x + 60
        dispatch(view, t, t, MotionEvent.ACTION_DOWN, a to y)
        dispatch(view, t, t + 10, MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT), a to y, b to y)
        val finalY = if (scroll) y + 170 else y
        if (scroll) dispatch(view, t, t + 45, MotionEvent.ACTION_MOVE, a to finalY, b to finalY)
        dispatch(view, t, t + 65, MotionEvent.ACTION_POINTER_UP or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
            a to finalY, b to finalY)
        dispatch(view, t, t + 90, MotionEvent.ACTION_UP, a to finalY)
    }

    private fun dispatch(view: RemoteViewport, start: Long, now: Long, action: Int, vararg points: Pair<Float, Float>) {
        val props = Array(points.size) { n -> MotionEvent.PointerProperties().apply {
            id = n; toolType = MotionEvent.TOOL_TYPE_FINGER
        } }
        val coords = Array(points.size) { n -> MotionEvent.PointerCoords().apply {
            x = points[n].first; y = points[n].second; pressure = 1f; size = 1f
        } }
        val event = MotionEvent.obtain(start, now, action, points.size, props, coords, 0, 0,
            1f, 1f, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0)
        try { view.dispatchTouchEvent(event) } finally { event.recycle() }
    }

    private fun waitFor(app: ActivityScenario<MainActivity>, condition: (MainActivity) -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 25_000
        do {
            var matched = false
            app.onActivity {
                if (it.viewer.phase != ViewerModel.Phase.ChooseDisplay) assertNull(it.viewer.error)
                matched = condition(it)
            }
            if (matched) return
            SystemClock.sleep(100)
        } while (SystemClock.elapsedRealtime() < deadline)
        throw AssertionError("Fixture did not reach the expected state")
    }

    private companion object { const val TAG = "StreetlightInput" }
}
