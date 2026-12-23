package dev.streetlight.android

import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith

/** A game's settings (GAME-12), as the core keeps them */
@RunWith(AndroidJUnit4::class)
class GameSettingsTest {
    @Test fun settingsComeBackAsTheyWereKept() {
        val all = GameSettings(VideoMode.SMOOTH, ViewerModel.Quality.Economy, VideoCodec.HEVC, PadLayout.BOTH)
        assertEquals(all, GameSettings.parse(all.json()))
        assertEquals(GameSettings(), GameSettings.parse(GameSettings().json()))
        assertEquals(GameSettings(), GameSettings.parse("{}"))
        // Kept by another version, or for a viewer that offers more
        assertEquals(GameSettings(pads = PadLayout.STICKS),
            GameSettings.parse("""{"size":[2560,1440],"fps":120,"bitrate_kbps":80000,"codec":"Av1","pads":"sticks","later":1}"""))
    }
}
