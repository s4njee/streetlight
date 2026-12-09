package dev.streetlight.android

import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class DiagnosticsTest {
    @Test fun reportContainsOnlyTypedSupportFields() {
        val raw = JSONObject().put("video_frames_delivered", 182).put("frames_lost", 2)
            .put("frames_recovered", 7).put("max_recovery_ms", 403.2).put("rtt_ms", 17.0)
            .put("host", "secret-host.example").put("endpoint", "192.0.2.123")
            .put("pin", "8243").put("fingerprint", "redacted-marker").put("clipboard", "private text")
        val outcome = DiagnosticOutcome.from(ViewerModel.Phase.Connecting,
            "identity changed at secret-host.example with redacted-marker")
        val report = DiagnosticSnapshot(outcome,
            video = VideoSpec(123456L, 1280, 720, 30, VideoCodec.AVC, audio = true, control = false),
            playback = VideoMetrics(decoder = "c2.vendor.avc.decoder", decoded = 180, presented = 179, firstFrameMs = 240),
            delivery = DeliveryStats.parse(raw), audio = AudioMetrics(0, 3, 2, false), thermal = 0,
        ).render(DiagnosticEnvironment(
            api = 36, device = "Test Device", abi = "arm64-v8a", network = DiagnosticEnvironment.Network.WIFI,
            orientation = DiagnosticEnvironment.Orientation.LANDSCAPE,
        ))
        for (expected in listOf("Android API 36", "Host identity could not be verified", "c2.vendor.avc.decoder",
            "Transport delivered 182, lost 2, repaired 7", "recovery 403 ms", "Audio underruns 2",
            "First presented frame 240 ms", "Landscape")) assertTrue(report.contains(expected))
        for (privateValue in listOf("secret-host.example", "192.0.2.123", "8243", "redacted-marker", "private text", "123456"))
            assertFalse(report.contains(privateValue))
    }

    @Test fun addressErrorDoesNotEndUpInAnAppReport() {
        ActivityScenario.launch(MainActivity::class.java).use { app ->
            app.onActivity {
                val badAddress = "private.example/secret-path"
                it.viewer.address = badAddress
                it.viewer.connect()
                val report = it.viewer.diagnosticReport()
                assertTrue(report.contains("Invalid host address"))
                assertFalse(report.contains("private.example"))
                assertFalse(report.contains("secret-path"))
            }
        }
    }
}
