package dev.streetlight.android

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.io.File

/** Run only on a disposable emulator, without touching the user's normal profiles. */
@RunWith(AndroidJUnit4::class)
class UpgradePersistenceTest {
    @Test fun appUpgradeRetainsTrustUntilUninstall() = runBlocking {
        val args = InstrumentationRegistry.getArguments()
        val stage = args.getString("upgradeStage")
        val endpoint = args.getString("upgradeFixture")
        val pin = args.getString("upgradePin")
        assumeTrue("Only run against the upgrade fixture on a disposable Android emulator",
            android.os.Build.HARDWARE in listOf("ranchu", "goldfish") && stage in listOf("seed", "verify", "fresh") &&
                !endpoint.isNullOrBlank() && pin?.matches(Regex("[0-9]{4}")) == true)
        val directory = File(InstrumentationRegistry.getInstrumentation().targetContext.noBackupFilesDir, "upgrade-scratch")
        val saved = HostProfiles.load(directory)
        val recovered = saved.singleOrNull()
        if (stage == "verify") {
            assertNotNull("Lost profile across APK upgrade", recovered)
            assertEquals("Upgrade fixture", recovered?.alias)
        } else assertTrue("Expected fresh app data for $stage", saved.isEmpty())
        val peer = NativeSession()
        try {
            val caps = JSONObject().put("codecs", JSONArray().put("H264")).put("hdr", false)
                .put("max_width", 1280).put("max_height", 720).put("max_fps", 30)
                .put("audio_channels", 0)
            val welcome = peer.connect(endpoint!!, "Android upgrade fixture", directory, caps, recovered?.fingerprint)
            assertEquals("Streetlight Android bridge fixture", welcome.getString("host_name"))
            val paired = welcome.getBoolean("paired")
            when (stage) {
                "seed" -> {
                    assertFalse(paired)
                    assertTrue(peer.pair(pin!!))
                    val host = HostProfiles.load(directory).single()
                    assertTrue(HostProfiles.edit(directory, host, "Upgrade fixture", endpoint))
                }
                "verify" -> {
                    assertTrue("Server no longer recognizes the app identity", paired)
                    assertEquals(recovered!!.fingerprint, welcome.getString("host_fingerprint"))
                }
                "fresh" -> assertFalse("Uninstalled app unexpectedly retained the client identity", paired)
            }
        } finally {
            peer.close()
        }
    }
}
