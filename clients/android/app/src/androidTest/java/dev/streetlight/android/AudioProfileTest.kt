package dev.streetlight.android

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.Build
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class AudioProfileTest {
    @Test fun audioAndPinnedProfilesAgainstSyntheticMac() = runBlocking {
        val args = InstrumentationRegistry.getArguments()
        val address = args.getString("opusFixture")
        val pin = args.getString("opusPin")
        assumeTrue("Supply the isolated VideoToolbox/Opus fixture", address != null && pin != null)
        ActivityScenario.launch(MainActivity::class.java).use {
            verifyFixture(address!!, pin!!)
        }
    }

    private suspend fun verifyFixture(address: String, pin: String) {
        withTimeout(29_000) {
            val app = InstrumentationRegistry.getInstrumentation().targetContext
            val scratch = kotlin.io.path.createTempDirectory(app.cacheDir.toPath(), "audio-profile-").toFile()
            val peer = NativeSession()
            try {
                val caps = JSONObject().put("codecs", JSONArray().put("H264")).put("hdr", false)
                    .put("max_width", 1280).put("max_height", 720).put("max_fps", 30)
                    .put("cursor_metadata", false).put("audio_channels", 2)
                val welcome = peer.connect(address, "Android audio profile test", scratch, caps)
                assertEquals("Streetlight Mac synthetic lab", welcome.getString("host_name"))
                assertTrue(peer.pair(pin))
                val request = JSONObject("""{"display":{"width":1280,"height":720,"fps":30,"scale":1.0,"virtual_display":false},"codec":"H264","color":"Sdr709","bitrate_kbps":6000,"fec_percent":10,"max_shard_bytes":1200,"pace_mbps":35,"app":null}""")
                val spec = VideoSpec(peer.start(request))
                assertTrue("Fixture did not grant stereo audio", spec.audio)
                val reader = peer.pcmReader(spec.generation)
                val track = AudioTrack.Builder()
                    .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
                    .setAudioFormat(AudioFormat.Builder().setSampleRate(48_000)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
                    .setBufferSizeInBytes(48_000 * 4 / 5)
                    .setTransferMode(AudioTrack.MODE_STREAM).build()
                try {
                    assertEquals(AudioTrack.STATE_INITIALIZED, track.state)
                    track.setVolume(0f)
                    if (Build.VERSION.SDK_INT >= 31) track.setStartThresholdInFrames(960)
                    track.play()
                    var peak = 0
                    for (i in 0 until 40) {
                        var frame = reader.read()
                        while (frame == null) { delay(4); frame = reader.read() }
                        val length = frame.bytes.remaining()
                        assertEquals(960, length)
                        assertEquals(length, track.write(frame.bytes, length, AudioTrack.WRITE_BLOCKING))
                        peak = maxOf(peak, frame.peak)
                    }
                    assertTrue("Expected a non-silent decoded stereo tone", peak > 50)
                    withTimeout(2500) {
                        while (track.playbackHeadPosition == 0) delay(20)
                    }
                } finally {
                    track.pause()
                    track.flush()
                    track.release()
                }
                peer.stop(spec.generation)
                peer.close()
                val saved = HostProfiles.load(scratch).single()
                assertEquals(welcome.getString("host_fingerprint"), saved.fingerprint)
                assertTrue(HostProfiles.edit(scratch, saved, "Mac test profile", address))
                val edited = HostProfiles.load(scratch).single()
                assertEquals(saved.fingerprint, edited.fingerprint)
                assertEquals("Mac test profile", edited.label)
                assertEquals(address, edited.route)
                val resume = NativeSession()
                try {
                    val pinned = resume.connect(edited.route, "Android audio profile test", scratch, caps, edited.fingerprint)
                    assertTrue(pinned.getBoolean("paired"))
                } finally { resume.close() }
                val mismatch = NativeSession()
                try {
                    val rejected = runCatching { mismatch.connect(address, "Android test", scratch, caps, "00".repeat(32)) }
                    assertTrue(rejected.exceptionOrNull()?.message.orEmpty().contains("identity changed"))
                } finally { mismatch.close() }
                assertTrue(HostProfiles.forget(scratch, edited))
                assertTrue(HostProfiles.load(scratch).isEmpty())
            } finally {
                peer.close()
                scratch.deleteRecursively()
            }
        }
    }
}
