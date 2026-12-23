package dev.streetlight.android

import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

/** The on-screen controller (GAME-6): its layout, and fingers through the native bridge. */
@RunWith(AndroidJUnit4::class)
class TouchControlsTest {
    private val layout = TouchLayout(listOf(TouchLayout.Place("a", -60f, -60f), TouchLayout.Place("left_stick", 90f, -90f)))

    @Test fun aLayoutIsKeptAsItWas() {
        val changed = layout.copy(gyro = TouchLayout.Gyro.AIMING, gyroSpeed = 1.5f)
        assertEquals(changed, TouchLayout.parse(changed.json()))
        val moved = layout.moved("a", 100f, 5f, 800f, 400f, 27f)
        assertEquals(TouchLayout.Place("a", 100f, 27f), moved.controls[0])
    }

    @Test fun fingersBecomeAControllersState() {
        val pad = RustBindings.touchNew(layout.json())
        RustBindings.touchResize(pad, 800f, 400f)
        assertFalse(RustBindings.touchFinger(pad, 1, 0, 400f, 200f))
        assertTrue(RustBindings.touchFinger(pad, 1, 0, 740f, 340f))
        assertTrue(RustBindings.touchFinger(pad, 2, 0, 90f, 310f))
        RustBindings.touchFinger(pad, 2, 1, 90f, 100f)
        assertArrayEquals(intArrayOf(1, 0, 32767, 0, 0, 0, 0), RustBindings.touchState(pad))
        RustBindings.touchClear(pad)
        assertArrayEquals(IntArray(7), RustBindings.touchState(pad))
        RustBindings.touchFree(pad)
    }
}
