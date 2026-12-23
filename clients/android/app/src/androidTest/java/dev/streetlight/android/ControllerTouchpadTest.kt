package dev.streetlight.android

import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith

/** A DualSense's touchpad (GAME-5), as the shared core reads it. */
@RunWith(AndroidJUnit4::class)
class ControllerTouchpadTest {
    @Test fun fingersArePlacedAcrossTheWholeTouchpad() {
        assertEquals(0, RemoteControllers.touchpadPlace(0f, 0f, 1919f))
        assertEquals(65535, RemoteControllers.touchpadPlace(1919f, 0f, 1919f))
        assertEquals(0, RemoteControllers.touchpadPlace(5f, 0f, 0f))
        assertEquals("""{"id":1,"fingers":[null,[3,4]]}""", RemoteControllers.touchpadJson(1, listOf(null, 3 to 4)).toString())
    }
}
