package dev.streetlight.android

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.view.View
import android.widget.FrameLayout
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.hypot
import kotlin.math.roundToInt

/** Where a game has its on-screen controls (GAME-6), as the core keeps it. */
internal data class TouchLayout(val controls: List<Place> = emptyList(), val gyro: Gyro = Gyro.OFF, val gyroSpeed: Float = 1f) {
    /** [x] and [y] are dp from the left and top edges, or when negative from the right and bottom ones. */
    data class Place(val control: String, val x: Float, val y: Float, val size: Float = 1f)

    enum class Gyro(val wire: String, val label: String) {
        OFF("off", "Off"), AIMING("aiming", "While the left trigger is held"), ALWAYS("always", "Always"),
    }

    fun json(): String = JSONObject().put("controls", JSONArray(controls.map {
        JSONObject().put("control", it.control).put("x", it.x.toDouble()).put("y", it.y.toDouble()).put("size", it.size.toDouble())
    })).put("gyro", gyro.wire).put("gyro_speed", gyroSpeed.toDouble()).toString()

    companion object {
        fun parse(json: String): TouchLayout {
            val all = JSONObject(json)
            val places = all.optJSONArray("controls") ?: JSONArray()
            return TouchLayout((0 until places.length()).map(places::getJSONObject).map {
                Place(it.getString("control"), it.getDouble("x").toFloat(), it.getDouble("y").toFloat(), it.optDouble("size", 1.0).toFloat())
            }, Gyro.entries.firstOrNull { it.wire == all.optString("gyro") } ?: Gyro.OFF, all.optDouble("gyro_speed", 1.0).toFloat())
        }

        /** The core's name for each control, what is drawn on it and what it's called */
        val all = listOf(
            Triple("left_stick", "", "Left stick"), Triple("right_stick", "", "Right stick"), Triple("dpad", "✛", "Arrows"),
            Triple("a", "A", "A"), Triple("b", "B", "B"), Triple("x", "X", "X"), Triple("y", "Y", "Y"),
            Triple("lb", "LB", "Left button"), Triple("rb", "RB", "Right button"),
            Triple("lt", "LT", "Left trigger"), Triple("rt", "RT", "Right trigger"),
            Triple("ls", "L3", "Left stick press"), Triple("rs", "R3", "Right stick press"),
            Triple("back", "⧉", "Back"), Triple("start", "☰", "Start"), Triple("guide", "⌂", "Guide"),
        )
        fun name(control: String?) = all.firstOrNull { it.first == control }?.third
    }
}

/**
 * The picture with a controller drawn over it. Each control is a view of its own beside the
 * picture's, so Android gives fingers next to them to the picture. The core turns fingers and
 * motion into a controller's state.
 */
internal class TouchControls(context: Context, val viewport: RemoteViewport, private val model: ViewerModel) : FrameLayout(context) {
    private var layout = TouchLayout()
    private var shown = false
    private var editing = false
    private var pad = 0L
    private var state = IntArray(7)
    private var sent = false
    private var nextFinger = 0L
    private val density = resources.displayMetrics.density
    private val controls = mutableListOf<ControlView>()

    private val sensors = context.getSystemService(SensorManager::class.java)
    private var listening = false
    private val motion = object : SensorEventListener {
        override fun onSensorChanged(event: SensorEvent) {
            if (pad == 0L) return
            // Display.getRotation counts the same quarters to the left.
            RustBindings.touchTurned(pad, event.values[0], event.values[1], event.values[2], display?.rotation ?: 0)
            changed()
        }
        override fun onAccuracyChanged(sensor: Sensor, accuracy: Int) {}
    }

    init { addView(viewport, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT)) }

    fun sync(next: TouchLayout, shown: Boolean, editing: Boolean) {
        if (next == layout && shown == this.shown && editing == this.editing) { controls.forEach(View::invalidate); return }
        this.shown = shown
        this.editing = editing
        layout = next
        rebuild()
    }

    private fun rebuild() {
        release()
        controls.forEach(::removeView)
        controls.clear()
        if (pad != 0L) RustBindings.touchFree(pad)
        pad = if (shown) RustBindings.touchNew(layout.json()) else 0
        if (shown) layout.controls.forEachIndexed { index, place -> controls += ControlView(index, place.control).also(::addView) }
        listen()
        requestLayout()
    }

    private fun listen() {
        val wanted = shown && !editing && isAttachedToWindow && layout.gyro != TouchLayout.Gyro.OFF
        if (wanted == listening) return
        listening = wanted
        val gyro = sensors?.getDefaultSensor(Sensor.TYPE_GYROSCOPE)
        if (wanted && gyro != null) sensors?.registerListener(motion, gyro, SensorManager.SENSOR_DELAY_GAME)
        else sensors?.unregisterListener(motion)
    }

    override fun onAttachedToWindow() { super.onAttachedToWindow(); if (shown && pad == 0L) rebuild() else listen() }

    override fun onDetachedFromWindow() {
        release()
        super.onDetachedFromWindow()
        listening = false
        sensors?.unregisterListener(motion)
        if (pad != 0L) RustBindings.touchFree(pad)
        pad = 0
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        if (pad == 0L) return
        RustBindings.touchResize(pad, (right - left) / density, (bottom - top) / density)
        controls.forEach { it.place() }
    }

    /** Lets go of everything. */
    fun release() {
        if (pad == 0L) return
        controls.forEach { it.fingers.clear() }
        RustBindings.touchClear(pad)
        changed()
    }

    private fun changed() {
        val now = if (editing) IntArray(7) else RustBindings.touchState(pad)
        if (now.contentEquals(state) || (!sent && now.all { it == 0 })) return
        state = now
        sent = model.touched(pad) || sent
        controls.forEach(View::invalidate)
    }

    @SuppressLint("ViewConstructor")
    private inner class ControlView(val index: Int, val control: String) : View(context) {
        val fingers = mutableMapOf<Int, Long>()
        private var radius = 0f
        private var grab: Pair<Float, Float>? = null
        private val paint = Paint(Paint.ANTI_ALIAS_FLAG)

        init { contentDescription = "Controller: ${TouchLayout.name(control)}" }

        fun place() {
            val (x, y, r) = RustBindings.touchSpot(pad, index)?.map { it * density } ?: return
            radius = r
            val reach = r * 1.2f
            layout((x - reach).roundToInt(), (y - reach).roundToInt(), (x + reach).roundToInt(), (y + reach).roundToInt())
        }

        @SuppressLint("ClickableViewAccessibility")
        override fun onTouchEvent(event: MotionEvent): Boolean {
            if (editing) return drag(event)
            fun finger(phase: Int, index: Int, id: Long) =
                RustBindings.touchFinger(pad, id, phase, (left + event.getX(index)) / density, (top + event.getY(index)) / density)
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                    val id = ++nextFinger
                    if (!finger(0, event.actionIndex, id)) return event.actionMasked != MotionEvent.ACTION_DOWN
                    fingers[event.getPointerId(event.actionIndex)] = id
                    performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                }
                MotionEvent.ACTION_MOVE -> repeat(event.pointerCount) { n -> fingers[event.getPointerId(n)]?.let { finger(1, n, it) } }
                MotionEvent.ACTION_POINTER_UP -> fingers.remove(event.getPointerId(event.actionIndex))?.let { finger(2, event.actionIndex, it) }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                    fingers.values.forEach { finger(2, 0, it) }
                    fingers.clear()
                }
            }
            changed()
            return true
        }

        private fun drag(event: MotionEvent): Boolean {
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    if (hypot(event.x - width / 2f, event.y - height / 2f) > width / 2f) return false
                    grab = event.x to event.y
                    model.touchSelected = control
                    controls.forEach(View::invalidate)
                }
                MotionEvent.ACTION_MOVE -> grab?.let { (x, y) ->
                    offsetLeftAndRight((event.x - x).roundToInt())
                    offsetTopAndBottom((event.y - y).roundToInt())
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> if (grab != null) {
                    grab = null
                    val (x, y) = (left + width / 2f) / density to (top + height / 2f) / density
                    model.touchLayout = model.touchLayout.moved(control, x, y, parentWidth / density, parentHeight / density, radius / density)
                }
            }
            return true
        }

        override fun onDraw(canvas: Canvas) {
            val (cx, cy) = width / 2f to height / 2f
            val held = when (control) {
                "lt" -> state[5] > 0
                "rt" -> state[6] > 0
                "dpad" -> state[0] shr 11 and 15 != 0
                else -> bits[control]?.let { state[0] shr it and 1 != 0 } == true
            }
            paint.style = Paint.Style.FILL
            paint.color = if (held) 0x73FFFFFF else 0x4D000000
            canvas.drawCircle(cx, cy, radius, paint)
            paint.style = Paint.Style.STROKE
            val picked = editing && model.touchSelected == control
            paint.strokeWidth = (if (picked) 3f else 1.5f) * density
            paint.color = if (picked) 0xFFFFA726.toInt() else 0x99FFFFFF.toInt()
            canvas.drawCircle(cx, cy, radius - density, paint)
            paint.style = Paint.Style.FILL
            if (control.endsWith("_stick")) {
                val at = if (control == "left_stick") 1 else 3
                paint.color = 0x80FFFFFF.toInt()
                canvas.drawCircle(cx + state[at] / 32767f * radius / 2, cy - state[at + 1] / 32767f * radius / 2, radius * 0.4f, paint)
            } else {
                val mark = TouchLayout.all.firstOrNull { it.first == control }?.second ?: return
                paint.color = Color.WHITE
                paint.textAlign = Paint.Align.CENTER
                paint.textSize = radius * (if (control == "dpad") 1.3f else if (mark.length > 1) 0.7f else 0.9f)
                canvas.drawText(mark, cx, cy - (paint.ascent() + paint.descent()) / 2, paint)
            }
        }
    }

    private val parentWidth get() = width
    private val parentHeight get() = height

    companion object {
        private val bits = mapOf("a" to 0, "b" to 1, "x" to 2, "y" to 3, "lb" to 4, "rb" to 5, "back" to 6, "start" to 7, "guide" to 8, "ls" to 9, "rs" to 10)
    }
}

/** With a control's middle at a point, measured from the edges it's nearest. */
internal fun TouchLayout.moved(control: String, x: Float, y: Float, width: Float, height: Float, radius: Float): TouchLayout {
    fun from(at: Float, length: Float) = at.coerceIn(radius, maxOf(radius, length - radius)).let { if (it < length / 2) it else it - length }
    return copy(controls = controls.map { if (it.control == control) it.copy(x = from(x, width), y = from(y, height)) else it })
}
