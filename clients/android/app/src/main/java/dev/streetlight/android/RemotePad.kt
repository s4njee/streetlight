package dev.streetlight.android

import android.content.Context
import android.os.Build
import android.view.HapticFeedbackConstants
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import kotlin.math.abs
import kotlin.math.hypot

/** This device as a trackpad and keyboard for a saved computer, with no picture (DESK-14). */
internal class RemotePad(private val scope: CoroutineScope) {
    var host by mutableStateOf<SavedHost?>(null)
        private set
    var live by mutableStateOf(false)
        private set
    var problem by mutableStateOf<String?>(null)
        private set
    var typesText = false
        private set
    /** What to tell the person while the PC is locked (DESK-13) */
    var lockMessage by mutableStateOf<String?>(null)
        private set
    private var session: NativeSession? = null
    private var generation = 0L
    private var work: Job? = null

    fun open(host: SavedHost, dataDir: File) {
        close()
        this.host = host
        val peer = try { NativeSession() } catch (_: LinkageError) {
            problem = "Could not load the Streetlight native library."
            return
        }
        session = peer
        work = scope.launch {
            try {
                // It takes no video, but every connection says what it could.
                val caps = JSONObject().put("codecs", JSONArray().put("H264")).put("hdr", false).put("max_width", 1280)
                    .put("max_height", 720).put("max_fps", 60).put("cursor_metadata", false).put("audio_channels", 0)
                val welcome = peer.connect(host.route, Build.MODEL.take(60), dataDir, caps, host.fingerprint)
                check(welcome.getBoolean("paired")) { "${host.label} no longer knows this device. Connect to it to pair again." }
                check(welcome.optJSONObject("capabilities").hasExtension(INPUT_ONLY)) { "${host.label} can't be used this way." }
                val pad = peer.trackpad()
                if (session !== peer) return@launch
                generation = pad.getLong("generation")
                typesText = pad.getBoolean("text")
                live = peer.controlGate(generation, true)
                check(live) { "${host.label} gave this device no control." }
                while (true) {
                    delay(500)
                    val stats = peer.stats()
                    stats.optString("stop_reason").takeIf { it.isNotEmpty() && it != "null" }?.let { error(it) }
                    lockMessage = if (stats.isNull("lock")) null else stats.getString("lock")
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (session === peer) {
                    problem = failure.message ?: "The connection ended."
                    end()
                }
            }
        }
    }

    private fun end() {
        live = false
        lockMessage = null
        session?.cancel()
        session = null
        generation = 0
    }

    fun retry(dataDir: File) { host?.let { open(it, dataDir) } }

    /** The app left the screen; [resume] connects again. */
    fun pause() {
        work?.cancel()
        work = null
        end()
    }

    fun resume(dataDir: File) { if (session == null && problem == null) retry(dataDir) }

    fun close() {
        pause()
        problem = null
        host = null
    }

    fun send(type: String, vararg fields: Pair<String, Any>): Boolean = live &&
        session?.orderedInput(generation, JSONObject().put(type, JSONObject(mapOf(*fields)))) == true

    fun retype(old: String, new: String): Boolean {
        if (!live) return false
        val typed = runCatching { RustBindings.retype(old, new) }.getOrNull() ?: return false
        return typed.isEmpty() || session?.orderedInput(generation, JSONObject().put("Text", typed)) == true
    }

    companion object {
        private const val INPUT_ONLY = 17

        /** How far the pointer goes for each dp of a finger at [speed] dp per ms: slowly for aiming, further for a flick */
        fun gain(speed: Float): Float = 1f + 2f * ((speed - 0.15f) / 1.2f).coerceIn(0f, 1f)
    }
}

/** The surface: one finger moves and taps, two scroll and right-click, a held one drags. */
internal class RemotePadView(context: Context, private val pad: RemotePad) : View(context) {
    val keyboard = RemoteKeyboard(this, object : RemoteKeyboard.Link {
        override val live get() = pad.live
        override val typesText get() = pad.typesText
        override fun key(code: Int, down: Boolean) = pad.send("Key", "code" to code, "down" to down)
        override fun retype(old: String, new: String) = pad.retype(old, new)
    })
    init { keyboard.onRelease = pad::close }
    private val density = resources.displayMetrics.density
    private val slop = ViewConfiguration.get(context).scaledTouchSlop
    private var fingers = 0
    private var moved = false
    private var dragging = false
    private var last = Point(0f, 0f)
    private var origin = last
    private var lastTime = 0L
    private var startedAt = 0L
    private var restX = 0f
    private var restY = 0f
    private val hold = Runnable {
        if (fingers == 1 && !moved && button("Left", true)) {
            dragging = true
            performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
        }
    }

    init {
        isFocusableInTouchMode = true
        contentDescription = "Trackpad"
    }

    private fun button(name: String, down: Boolean) = pad.send("MouseButton", "button" to name, "down" to down)

    private fun click(name: String) {
        button(name, true)
        button(name, false)
    }

    private fun center(event: MotionEvent): Point {
        val left = (0 until event.pointerCount).filter { event.actionMasked != MotionEvent.ACTION_POINTER_UP || it != event.actionIndex }
        return Point(left.map { event.getX(it) }.average().toFloat(), left.map { event.getY(it) }.average().toFloat())
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                parent.requestDisallowInterceptTouchEvent(true)
                fingers = 1
                moved = false
                origin = Point(event.x, event.y)
                startedAt = event.eventTime
                restX = 0f
                restY = 0f
                postDelayed(hold, ViewConfiguration.getLongPressTimeout().toLong())
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                removeCallbacks(hold)
                fingers = maxOf(fingers, event.pointerCount)
                origin = center(event)
            }
            MotionEvent.ACTION_MOVE -> {
                val now = center(event)
                if (!moved && !dragging && hypot(now.x - origin.x, now.y - origin.y) > slop) {
                    moved = true
                    removeCallbacks(hold)
                }
                if (moved || dragging) travel((now.x - last.x) / density, (now.y - last.y) / density, event.eventTime - lastTime)
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                removeCallbacks(hold)
                val quick = event.eventTime - startedAt < ViewConfiguration.getLongPressTimeout()
                if (dragging) button("Left", false)
                else if (event.actionMasked == MotionEvent.ACTION_UP && !moved && quick) when (fingers) {
                    1 -> { performClick(); click("Left") }
                    2 -> click("Right")
                    3 -> click("Middle")
                }
                dragging = false
                fingers = 0
            }
        }
        if (event.actionMasked != MotionEvent.ACTION_UP) last = center(event)
        lastTime = event.eventTime
        return true
    }

    override fun performClick(): Boolean = super.performClick()

    private fun travel(dx: Float, dy: Float, ms: Long) {
        val scrolls = fingers >= 2 && !dragging
        val scale = if (scrolls) 6f else RemotePad.gain(hypot(dx, dy) / ms.coerceAtLeast(1)) * 1.5f
        restX += dx * scale
        restY += dy * scale
        val (x, y) = restX.toInt() to restY.toInt()
        if (x == 0 && y == 0) return
        restX -= x
        restY -= y
        if (scrolls) pad.send("Scroll", "dx" to if (abs(x) > abs(y)) -x else 0, "dy" to if (abs(x) > abs(y)) 0 else y)
        else pad.send("MouseMove", "dx" to x, "dy" to y)
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean = keyboard.pressed(event) || super.onKeyDown(keyCode, event)
    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean = keyboard.released(event) || super.onKeyUp(keyCode, event)
    override fun onCheckIsTextEditor(): Boolean = keyboard.typing
    override fun onCreateInputConnection(outAttrs: EditorInfo): BaseInputConnection? = keyboard.connection(outAttrs)

    override fun onDetachedFromWindow() {
        removeCallbacks(hold)
        keyboard.reset()
        super.onDetachedFromWindow()
    }
}

@Composable
internal fun RemotePadScreen(pad: RemotePad, modifier: Modifier, retry: () -> Unit) {
    val host = pad.host ?: return
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    var view by remember { mutableStateOf<RemotePadView?>(null) }
    Column(modifier.imePadding().padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
            Column {
                Text(host.label, style = MaterialTheme.typography.titleMedium)
                Text(if (pad.live) "Trackpad and keyboard" else if (pad.problem == null) "Connecting" else "Not connected",
                    color = muted, style = MaterialTheme.typography.bodySmall)
            }
            TextButton(onClick = pad::close) { Text("Done") }
        }
        pad.problem?.let {
            Text(it, color = MaterialTheme.colorScheme.error)
            TextButton(onClick = retry) { Text("Try again") }
        }
        pad.lockMessage?.let { Text(it) }
        if (pad.live) {
            Row(Modifier.horizontalScroll(rememberScrollState()), verticalAlignment = Alignment.CenterVertically) {
                TextButton(onClick = { view?.keyboard?.show() }) { Text("Keyboard") }
                for ((label, spoken, code) in KEYS) TextButton(modifier = Modifier.semantics { contentDescription = spoken },
                    onClick = { view?.keyboard?.shortcut(code) }) { Text(label, Modifier.clearAndSetSemantics {}) }
                for ((label, code) in listOf("Ctrl" to RemoteKeys.CTRL, "Alt" to RemoteKeys.ALT, "Shift" to RemoteKeys.SHIFT, "Meta" to RemoteKeys.META))
                    FilterChip(modifier = Modifier.padding(horizontal = 3.dp), selected = view?.keyboard?.nextModifiers?.contains(code) == true,
                        onClick = { view?.keyboard?.toggleModifier(code) }, label = { Text(label) })
            }
            Box(Modifier.weight(1f).fillMaxWidth().background(MaterialTheme.colorScheme.surface, MaterialTheme.shapes.large)) {
                AndroidView(factory = { RemotePadView(it, pad).also { made -> view = made } }, modifier = Modifier.fillMaxSize(),
                    onRelease = { if (view === it) view = null })
            }
            Text("Tap to click, with two fingers to right-click. Slide two fingers to scroll, and hold to drag.",
                color = muted, style = MaterialTheme.typography.bodySmall)
        }
    }
}

private val KEYS = listOf(Triple("Esc", "Escape", RemoteKeys.ESC), Triple("Tab", "Tab", RemoteKeys.TAB), Triple("←", "Left arrow", 105),
    Triple("↑", "Up arrow", 103), Triple("↓", "Down arrow", 108), Triple("→", "Right arrow", 106), Triple("Enter", "Enter", RemoteKeys.ENTER),
    Triple("⏯", "Play or pause", 164), Triple("Vol −", "Volume down", 114), Triple("Vol +", "Volume up", 115), Triple("Mute", "Mute", 113))
