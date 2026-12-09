package dev.streetlight.android

import android.os.SystemClock
import android.util.Log
import android.view.accessibility.AccessibilityNodeInfo
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class SessionChatUiTest {
    @Test fun chatDoesNotArmInputOrEndPlayback() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val args = InstrumentationRegistry.getArguments()
        val endpoint = args.getString("chatFixture")
        val tag = args.getString("fixtureRunTag")
        assumeTrue(!endpoint.isNullOrBlank() && !tag.isNullOrBlank())
        val scratch = kotlin.io.path.createTempDirectory(instrumentation.targetContext.cacheDir.toPath(), "chat-ui-").toFile()
        val ui = instrumentation.uiAutomation
        try {
            ActivityScenario.launch(MainActivity::class.java).use { app ->
                app.onActivity {
                    it.viewer.dataDir = scratch
                    it.viewer.address = endpoint!!
                    it.viewer.connect()
                }
                var prompted = false
                await("live fixture") {
                    var ready = false
                    app.onActivity {
                        val model = it.viewer
                        assertNull(model.error)
                        model.hostName?.let { name -> assertEquals("Streetlight Android bridge fixture", name) }
                        model.pin?.takeIf { !prompted }?.let { pin ->
                            prompted = true
                            Log.i("StreetlightChat", "FIXTURE_CHAT_PIN $tag $pin")
                        }
                        ready = model.canChat && model.metrics.presented >= 5
                    }
                    ready
                }
                var generation = 0L
                app.onActivity {
                    generation = checkNotNull(it.viewer.stream).generation
                    assertFalse(it.viewer.controlling)
                }
                fun node(predicate: (AccessibilityNodeInfo) -> Boolean): AccessibilityNodeInfo? {
                    fun find(parent: AccessibilityNodeInfo): AccessibilityNodeInfo? {
                        if (parent.isVisibleToUser && predicate(parent)) return parent
                        for (index in 0 until parent.childCount) {
                            parent.getChild(index)?.let { find(it)?.let { discovered -> return discovered } }
                        }
                        return null
                    }
                    return ui.rootInActiveWindow?.let(::find)
                }
                fun click(label: String) {
                    await(label) {
                        var button = node { it.text?.toString() == label }
                        while (button != null && !button.isClickable) button = button.parent
                        button?.performAction(AccessibilityNodeInfo.ACTION_CLICK) == true
                    }
                }
                assertNull("A host message should not open chat", node { it.text?.toString() == "Session chat" })
                click("Chat")
                await("host message") { node { it.text?.toString() == "Fixture ready\nこんにちは" } != null }
                assertNull("Chat should not focus the editor on arrival", node { it.isEditable && it.isFocused })
                click("Close")
                await("session strip") { node { it.text?.toString() == "View only" } != null }
                app.onActivity {
                    assertEquals(generation, it.viewer.stream?.generation)
                    assertEquals(ViewerModel.Phase.Viewing, it.viewer.phase)
                    assertFalse(it.viewer.controlling)
                    it.viewer.disconnect()
                }
            }
        } finally {
            scratch.deleteRecursively()
        }
    }

    private fun await(label: String, isReady: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 20_000
        do {
            if (isReady()) return
            SystemClock.sleep(100)
        } while (SystemClock.elapsedRealtime() < deadline)
        fail("Chat UI did not reach $label")
    }
}
