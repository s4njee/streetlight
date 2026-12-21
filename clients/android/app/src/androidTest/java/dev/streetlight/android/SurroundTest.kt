package dev.streetlight.android

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

/** Stereo, 5.1 and 7.1 from the host (GAME-9). */
@RunWith(AndroidJUnit4::class)
class SurroundTest {
    private fun info(channels: Int) = JSONObject().put("generation", 7L).put("width", 1280).put("height", 720)
        .put("fps", 60).put("codec", "H264").put("color", "Sdr709").put("audio_channels", channels)
        .put("audio_sample_rate", 48_000).put("permissions", JSONObject().put("audio", true))

    @Test fun theStreamsLayoutReachesPlayback() {
        for (channels in listOf(2, 6, 8)) {
            val spec = VideoSpec(info(channels))
            assertTrue(spec.audio)
            assertEquals(channels, spec.audioChannels)
        }
        assertFalse("no layout Android can play", VideoSpec(info(4)).audio)
    }

    @Test fun theViewerAsksForWhatItsSpeakersCanPlay() {
        assertEquals(listOf(2, 2, 6, 6, 8, 8), listOf(1, 2, 6, 7, 8, 12).map(AudioPlayback::layoutFor))
        val asked = AudioPlayback.channelsToAsk(InstrumentationRegistry.getInstrumentation().targetContext)
        assertTrue(asked in AudioPlayback.LAYOUTS)
    }
}
