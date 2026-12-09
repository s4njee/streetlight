package dev.streetlight.android

import android.app.Dialog
import android.content.ClipData
import android.content.ClipboardManager
import android.os.Build
import android.os.SystemClock
import android.util.Log
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.TextView
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class ClipboardUiTest {
    @Test fun explicitForegroundActionsUseTheAndroidClipboard() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val args = InstrumentationRegistry.getArguments()
        val endpoint = args.getString("clipboardFixture")
        val tag = args.getString("fixtureRunTag")
        assumeTrue("Run the clipboard UI test on a disposable emulator.",
            Build.HARDWARE in listOf("ranchu", "goldfish") && !endpoint.isNullOrBlank() && !tag.isNullOrBlank())
        val dir = kotlin.io.path.createTempDirectory(instrumentation.targetContext.cacheDir.toPath(), "clipboard-ui-").toFile()
        val manager = checkNotNull(instrumentation.targetContext.getSystemService(ClipboardManager::class.java))
        val ui = instrumentation.uiAutomation
        val initial = "Android initial selection"
        val outgoing = "Android exchange 🐦\nsecond line\n"
        fun setText(text: String) = manager.setPrimaryClip(ClipData.newPlainText("isolated Android fixture", text))
        fun localText() = ClipboardText.extract(manager.primaryClip)
        try {
            ActivityScenario.launch(MainActivity::class.java).use { app ->
                await(app) { it.hasWindowFocus() }
                app.onActivity {
                    setText(initial)
                    it.viewer.dataDir = dir
                    it.viewer.address = endpoint!!
                    it.viewer.connect()
                }
                var prompted = false
                await(app) {
                    val model = it.viewer
                    model.hostName?.let { host -> assertEquals("Streetlight Android bridge fixture", host) }
                    if (!prompted && model.pin != null) {
                        prompted = true
                        Log.i(TAG, "CLIPBOARD_UI_PIN $tag ${model.pin}")
                    }
                    model.metrics.presented > 0
                }
                app.onActivity {
                    assertTrue(it.viewer.canReadClipboard && it.viewer.canWriteClipboard)
                    assertFalse(it.viewer.canControl)
                    assertEquals(initial, localText())
                }
                fun click(label: String) {
                    fun find(node: AccessibilityNodeInfo, button: AccessibilityNodeInfo?): Boolean {
                        val candidate = if (node.isClickable) node else button
                        if (node.isVisibleToUser && node.text?.toString() == label
                            && candidate?.performAction(AccessibilityNodeInfo.ACTION_CLICK) == true) return true
                        for (n in 0 until node.childCount) {
                            if (node.getChild(n)?.let { find(it, candidate) } == true) return true
                        }
                        return false
                    }
                    val deadline = SystemClock.elapsedRealtime() + 5000
                    while (SystemClock.elapsedRealtime() < deadline) {
                        if (ui.rootInActiveWindow?.let { find(it, null) } == true) return
                        SystemClock.sleep(100)
                    }
                    throw AssertionError("Could not activate clipboard action $label")
                }
                click("Clipboard")
                app.onActivity { assertEquals(initial, localText()) }
                click("Copy host clipboard")
                await(app) { it.viewer.clipboardStatus.orEmpty().startsWith("Host text copied") }
                app.onActivity { assertEquals("Fixture clipboard\nこんにちは 🌍\n", localText()) }
                lateinit var overlay: Dialog
                app.onActivity {
                    overlay = Dialog(it).apply {
                        setContentView(TextView(it).apply { text = "Focus loss fixture" })
                        show()
                    }
                }
                await(app) { !it.hasWindowFocus() }
                app.onActivity {
                    it.viewer.exchangeClipboard(true)
                    it.viewer.exchangeClipboard(false)
                    assertFalse(it.viewer.clipboardBusy)
                    overlay.dismiss()
                }
                await(app) { it.hasWindowFocus() }
                app.onActivity { setText(outgoing) }
                click("Send tablet clipboard")
                await(app) { it.viewer.clipboardStatus.orEmpty().startsWith("Text sent") }
                app.onActivity { setText("Another local item") }
                click("Copy host clipboard")
                await(app) { it.viewer.clipboardStatus.orEmpty().startsWith("Host text copied") }
                app.onActivity {
                    assertEquals(outgoing, localText())
                    assertFalse(it.viewer.controlling)
                    it.viewer.disconnect()
                }
            }
        } finally {
            dir.deleteRecursively()
        }
    }

    private fun await(app: ActivityScenario<MainActivity>, expected: (MainActivity) -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 20_000
        do {
            var matched = false
            app.onActivity {
                assertNull(it.viewer.error)
                matched = expected(it)
            }
            if (matched) return
            SystemClock.sleep(100)
        } while (SystemClock.elapsedRealtime() < deadline)
        fail("Clipboard UI did not reach the expected state")
    }

    private companion object { const val TAG = "StreetlightClipboard" }
}
