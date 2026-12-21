package dev.streetlight.android

import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

/** A desktop on a monitor of its own that turns with the screen (DESK-2). */
@RunWith(AndroidJUnit4::class)
class OwnMonitorTest {
    @Test fun theMonitorTakesTheScreensShapeWithinTheMode() {
        assertEquals(1280 to 576, VideoMode.STANDARD.fit(2400, 1080))
        assertEquals("turned with the screen", 576 to 1280, VideoMode.STANDARD.fit(1080, 2400))
        assertEquals(1920 to 864, VideoMode.SMOOTH.fit(2400, 1080))
        assertEquals("even pixels, never larger than the screen", 1000 to 600, VideoMode.SMOOTH.fit(1001, 601))
        assertNull(VideoMode.STANDARD.fit(0, 0))
    }

    @Test fun aTurnedMonitorIsWithinTheMode() {
        val request = VideoProfile(VideoMode.STANDARD, VideoCodec.AVC).request(10_000, 576 to 1280)
            .getJSONObject("display")
        assertEquals(576, request.getInt("width"))
        assertEquals(1280, request.getInt("height"))
        assertTrue(request.getBoolean("virtual_display"))
        val mirrored = VideoProfile(VideoMode.STANDARD, VideoCodec.AVC).request(10_000).getJSONObject("display")
        assertFalse(mirrored.getBoolean("virtual_display"))
        val portrait = VideoSpec(7L, 576, 1280, 30, VideoCodec.AVC, audio = false, control = true)
        assertTrue(VideoProfile(VideoMode.STANDARD, VideoCodec.AVC).accepts(portrait))
        val tooLarge = VideoSpec(7L, 1280, 1280, 30, VideoCodec.AVC, audio = false, control = true)
        assertFalse(VideoProfile(VideoMode.STANDARD, VideoCodec.AVC).accepts(tooLarge))
    }
}
