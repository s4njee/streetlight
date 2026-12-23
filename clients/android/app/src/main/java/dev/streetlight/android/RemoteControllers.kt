package dev.streetlight.android

import android.content.Context
import android.graphics.Color
import android.hardware.BatteryState
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.hardware.input.InputManager
import android.hardware.lights.Light
import android.hardware.lights.LightState
import android.hardware.lights.LightsManager
import android.hardware.lights.LightsRequest
import android.os.Build
import android.os.CombinedVibration
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.os.VibrationEffect
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import androidx.annotation.RequiresApi
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.abs

/**
 * Forwards game controllers while the viewer controls the host: up to four, numbered as they
 * arrive. A DualSense becomes one on the host when it can present one (GAME-4), with its motion
 * sensors and battery (Android 12 and later), and shows the light bar the host's game sets.
 * Rumble plays on any controller with motors.
 */
internal class RemoteControllers(context: Context) {
    /** One controller's buttons, sticks and triggers in the shared core's layout (`pad_buttons`). */
    data class State(val buttons: Int = 0, val lx: Int = 0, val ly: Int = 0, val rx: Int = 0, val ry: Int = 0,
                     val lt: Int = 0, val rt: Int = 0) {
        val neutral get() = this == State()
        fun json(id: Int): JSONObject = JSONObject().put("id", id).put("buttons", buttons.toLong() and 0xffffffffL)
            .put("lx", lx).put("ly", ly).put("rx", rx).put("ry", ry).put("lt", lt).put("rt", rt)
    }

    enum class Kind(val wire: String) { Xbox("Xbox"), DualSense("DualSense"), DualSenseEdge("DualSenseEdge") }

    private inner class Pad(val device: Int, val id: Int, val kind: Kind) {
        var keys = 0
        var hat = 0
        var digitalTriggers = 0
        var axes = State()
        var armed = false
        var sent: State? = null
        var battery: Pair<Int, Boolean>? = null
        var fingers: List<Pair<Int, Int>?> = listOf(null, null)
        var motion: Motion? = null
        var lights: Any? = null // LightsManager.LightsSession on Android 12 and later

        val state get() = axes.copy(buttons = keys or hat,
            lt = if (digitalTriggers and 1 != 0) 255 else axes.lt, rt = if (digitalTriggers and 2 != 0) 255 else axes.rt)
    }

    private val inputManager = context.getSystemService(InputManager::class.java)
    private val main = Handler(Looper.getMainLooper())
    private val pads = mutableMapOf<Int, Pad>()
    private var send: ((String, JSONObject) -> Boolean)? = null
    private var dualSense = false
    private var started = 0L
    /** The number the on-screen controller has (GAME-6) */
    private var onScreen: Int? = null

    private val devices = object : InputManager.InputDeviceListener {
        override fun onInputDeviceAdded(deviceId: Int) {}
        override fun onInputDeviceChanged(deviceId: Int) {}
        override fun onInputDeviceRemoved(deviceId: Int) { pads.remove(deviceId)?.let { detach(it, disconnect = true) } }
    }

    val active get() = send != null

    /** Starts forwarding through [send]; [presentsDualSense] says the host can present a DualSense. */
    fun start(presentsDualSense: Boolean, send: (String, JSONObject) -> Boolean) {
        stop()
        this.send = send
        dualSense = presentsDualSense
        started = SystemClock.elapsedRealtimeNanos()
        inputManager?.registerInputDeviceListener(devices, main)
    }

    /** Stops forwarding. The native gate disconnects every controller the host has from this viewer. */
    fun stop() {
        if (send == null) return
        inputManager?.unregisterInputDeviceListener(devices)
        pads.values.forEach { detach(it, disconnect = false) }
        pads.clear()
        send = null
        onScreen = null
    }

    /** A number for the on-screen controller that no other has, or null when four are connected. */
    fun numberOnScreen(): Int? {
        if (send == null) return null
        return onScreen ?: (3 downTo 0).firstOrNull { n -> pads.values.none { it.id == n } }.also { onScreen = it }
    }

    /** The on-screen controller is gone. */
    fun leaveScreen() {
        onScreen?.let { send?.invoke("GamepadDisconnected", JSONObject().put("id", it)) }
        onScreen = null
    }

    private fun detach(pad: Pad, disconnect: Boolean) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            pad.motion?.close()
            (pad.lights as? LightsManager.LightsSession)?.close()
            InputDevice.getDevice(pad.device)?.vibratorManager?.cancel()
        }
        pad.motion = null
        pad.lights = null
        if (disconnect && pad.sent != null) send?.invoke("GamepadDisconnected", JSONObject().put("id", pad.id))
    }

    private fun pad(device: InputDevice?): Pad? {
        if (device == null || !isController(device)) return null
        pads[device.id]?.let { return it }
        val id = (0..3).firstOrNull { n -> n != onScreen && pads.values.none { it.id == n } } ?: return null
        val kind = if (!dualSense || device.vendorId != SONY) Kind.Xbox else when (device.productId) {
            DUALSENSE -> Kind.DualSense
            DUALSENSE_EDGE -> Kind.DualSenseEdge
            else -> Kind.Xbox
        }
        val pad = Pad(device.id, id, kind)
        pads[device.id] = pad
        if (kind != Kind.Xbox && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) pad.motion = Motion(device, pad)
        return pad
    }

    /** A controller's button. True when it was forwarded, so Android leaves it alone. */
    fun key(event: KeyEvent): Boolean {
        if (send == null || event.keyCode !in buttons) return false
        val pad = pad(event.device) ?: return false
        val down = when (event.action) {
            KeyEvent.ACTION_DOWN -> true
            KeyEvent.ACTION_UP -> false
            else -> return true
        }
        when (event.keyCode) {
            KeyEvent.KEYCODE_BUTTON_L2 -> pad.digitalTriggers = flag(pad.digitalTriggers, 1, down)
            KeyEvent.KEYCODE_BUTTON_R2 -> pad.digitalTriggers = flag(pad.digitalTriggers, 2, down)
            else -> pad.keys = flag(pad.keys, buttons.getValue(event.keyCode), down)
        }
        update(pad)
        return true
    }

    /** A controller's sticks, triggers and hat. True when it was forwarded. */
    fun motion(event: MotionEvent): Boolean {
        if (send == null || !event.isFromSource(InputDevice.SOURCE_JOYSTICK) || event.actionMasked != MotionEvent.ACTION_MOVE)
            return false
        val device = event.device ?: return false
        val pad = pad(device) ?: return false
        fun has(axis: Int) = device.getMotionRange(axis, event.source) != null
        val (rightX, rightY) = if (!has(MotionEvent.AXIS_Z) && has(MotionEvent.AXIS_RX))
            MotionEvent.AXIS_RX to MotionEvent.AXIS_RY else MotionEvent.AXIS_Z to MotionEvent.AXIS_RZ
        fun value(axis: Int) = event.getAxisValue(axis)
        pad.axes = State(lx = stick(value(MotionEvent.AXIS_X)), ly = stick(-value(MotionEvent.AXIS_Y)),
            rx = stick(value(rightX)), ry = stick(-value(rightY)),
            lt = trigger(maxOf(value(MotionEvent.AXIS_LTRIGGER), value(MotionEvent.AXIS_BRAKE))),
            rt = trigger(maxOf(value(MotionEvent.AXIS_RTRIGGER), value(MotionEvent.AXIS_GAS))))
        val (x, y) = value(MotionEvent.AXIS_HAT_X) to value(MotionEvent.AXIS_HAT_Y)
        pad.hat = (if (y < -0.5f) 1 shl 11 else 0) or (if (y > 0.5f) 1 shl 12 else 0) or
            (if (x < -0.5f) 1 shl 13 else 0) or (if (x > 0.5f) 1 shl 14 else 0)
        update(pad)
        return true
    }

    /**
     * Whether a DualSense is in use whose touchpad only this app can read, by taking Android's
     * pointer. With a mouse or trackpad connected, that would take it too, so then it stays.
     */
    val wantsPointer get() = pads.values.any { it.kind != Kind.Xbox } && InputDevice.getDeviceIds().none { id ->
        InputDevice.getDevice(id)?.let { !it.isVirtual && it.isEnabled && it.vendorId != SONY &&
            it.sources and InputDevice.SOURCE_MOUSE == InputDevice.SOURCE_MOUSE } == true
    }

    /**
     * Fingers on a DualSense's touchpad (GAME-5), which Android gives an app that took the
     * pointer. False for any other device. The touchpad can be an input device of its own, so
     * it's matched to its controller by descriptor, or else by product.
     */
    fun touchpad(event: MotionEvent): Boolean {
        val device = event.device ?: return false
        if (send == null || device.vendorId != SONY || !event.isFromSource(InputDevice.SOURCE_TOUCHPAD)) return false
        val pad = pads[device.id] ?: pads.values.filter { it.kind != Kind.Xbox }.let { all ->
            fun find(test: (InputDevice) -> Boolean) = all.firstOrNull { pad -> InputDevice.getDevice(pad.device)?.let(test) == true }
            find { it.descriptor == device.descriptor } ?: find { it.productId == device.productId }
        } ?: return false
        if (pad.kind == Kind.Xbox) return false
        fun place(axis: Int, value: Float): Int {
            val range = device.getMotionRange(axis, InputDevice.SOURCE_TOUCHPAD) ?: return 0
            return touchpadPlace(value, range.min, range.max)
        }
        val lifted = when (event.actionMasked) {
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> -1
            MotionEvent.ACTION_POINTER_UP -> event.getPointerId(event.actionIndex)
            else -> null
        }
        val fingers = arrayOfNulls<Pair<Int, Int>>(2)
        if (lifted != -1) repeat(event.pointerCount) { n ->
            val id = event.getPointerId(n)
            if (id in 0..1 && id != lifted)
                fingers[id] = place(MotionEvent.AXIS_X, event.getX(n)) to place(MotionEvent.AXIS_Y, event.getY(n))
        }
        pad.keys = flag(pad.keys, TOUCHPAD, event.buttonState and MotionEvent.BUTTON_PRIMARY != 0)
        update(pad)
        val now = fingers.toList()
        if (pad.sent != null && now != pad.fingers && send?.invoke("PadTouchpad", touchpadJson(pad.id, now)) == true) pad.fingers = now
        return true
    }

    /**
     * Sends a controller's state when it changed. A controller is forwarded only once it has been
     * seen at rest, so nothing held when control began reaches the host.
     */
    private fun update(pad: Pad) {
        val state = pad.state
        if (!pad.armed) {
            if (!state.neutral) return
            pad.armed = true
            // A DualSense is made on the host now, so its motion has somewhere to go.
            if (pad.kind == Kind.Xbox) return
        } else if (state == pad.sent || (pad.sent == null && state.neutral)) return
        if (sendState(pad, state)) pad.sent = state
    }

    private fun sendState(pad: Pad, state: State): Boolean {
        val send = send ?: return false
        return if (pad.kind == Kind.Xbox && !dualSense) send("Gamepad", state.json(pad.id))
        else send("PadState", JSONObject().put("kind", pad.kind.wire).put("state", state.json(pad.id)))
    }

    /** Rumble and light bars from the host (`padFeedback`), and each DualSense's charge when [battery]. */
    fun feedback(feedback: JSONObject, battery: Boolean) {
        if (send == null || pads.isEmpty()) return
        val byId = pads.values.associateBy { it.id }
        feedback.optJSONArray("rumble")?.forEachObject { r ->
            val pad = byId[r.optInt("id", -1)] ?: return@forEachObject
            rumble(pad, r.optInt("low"), r.optInt("high"), r.optInt("duration_ms"))
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            feedback.optJSONArray("lights")?.forEachObject { l ->
                val pad = byId[l.optInt("id", -1)] ?: return@forEachObject
                val rgb = l.optJSONArray("rgb") ?: return@forEachObject
                light(pad, Color.rgb(rgb.optInt(0), rgb.optInt(1), rgb.optInt(2)), playerIndex(l.optInt("player")))
            }
            if (battery) pads.values.filter { it.kind != Kind.Xbox && it.sent != null }.forEach(::battery)
        }
    }

    private fun rumble(pad: Pad, low: Int, high: Int, durationMs: Int) {
        val device = InputDevice.getDevice(pad.device) ?: return
        fun amplitude(level: Int) = (level.coerceIn(0, 65535) * 255 / 65535)
        val (strong, weak) = amplitude(low) to amplitude(high)
        val duration = durationMs.toLong().coerceAtLeast(1)
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val manager = device.vibratorManager
                val ids = manager.vibratorIds
                if (ids.isEmpty()) return
                if (strong == 0 && weak == 0) { manager.cancel(); return }
                val combined = CombinedVibration.startParallel()
                if (ids.size >= 2) {
                    if (strong > 0) combined.addVibrator(ids[0], VibrationEffect.createOneShot(duration, strong))
                    if (weak > 0) combined.addVibrator(ids[1], VibrationEffect.createOneShot(duration, weak))
                } else {
                    combined.addVibrator(ids[0], VibrationEffect.createOneShot(duration, maxOf(strong, weak)))
                }
                manager.vibrate(combined.combine())
            } else {
                @Suppress("DEPRECATION") val vibrator = device.vibrator
                if (!vibrator.hasVibrator()) return
                if (strong == 0 && weak == 0) vibrator.cancel()
                else vibrator.vibrate(VibrationEffect.createOneShot(duration, maxOf(strong, weak)))
            }
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun light(pad: Pad, color: Int, player: Int) {
        val device = InputDevice.getDevice(pad.device) ?: return
        runCatching {
            val manager = device.lightsManager
            val request = LightsRequest.Builder()
            manager.lights.firstOrNull { it.hasRgbControl() }?.let {
                request.addLight(it, LightState.Builder().setColor(color).build())
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && player > 0) {
                manager.lights.firstOrNull { it.type == Light.LIGHT_TYPE_PLAYER_ID }?.let {
                    request.addLight(it, LightState.Builder().setPlayerId(player).build())
                }
            }
            val session = pad.lights as? LightsManager.LightsSession ?: manager.openSession().also { pad.lights = it }
            session.requestLights(request.build())
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun battery(pad: Pad) {
        val state = InputDevice.getDevice(pad.device)?.batteryState ?: return
        if (!state.isPresent || state.capacity.isNaN()) return
        val level = (state.capacity.coerceIn(0f, 1f) * 100).toInt() to (state.status == BatteryState.STATUS_CHARGING)
        if (level == pad.battery) return
        if (send?.invoke("PadBattery", JSONObject().put("id", pad.id).put("percent", level.first)
                .put("charging", level.second)) == true) pad.battery = level
    }

    /**
     * A DualSense's gyro and accelerometer. Android reports them in the controller's own axes,
     * which are SDL's: x right, y up, z toward the player, in rad/s and m/s².
     */
    @RequiresApi(Build.VERSION_CODES.S)
    private inner class Motion(device: InputDevice, private val pad: Pad) : SensorEventListener {
        private val sensors = device.sensorManager
        private var accel = floatArrayOf(0f, 9.80665f, 0f)

        init {
            listOfNotNull(sensors.getDefaultSensor(Sensor.TYPE_GYROSCOPE), sensors.getDefaultSensor(Sensor.TYPE_ACCELEROMETER))
                .forEach { sensors.registerListener(this, it, SensorManager.SENSOR_DELAY_FASTEST, main) }
        }

        fun close() = sensors.unregisterListener(this)

        override fun onSensorChanged(event: SensorEvent) {
            if (event.sensor.type == Sensor.TYPE_ACCELEROMETER) { accel = event.values.copyOf(3); return }
            if (event.sensor.type != Sensor.TYPE_GYROSCOPE || send == null) return
            // Motion alone arms a resting DualSense, so it reaches the host before any press.
            if (!pad.armed) update(pad)
            if (pad.sent == null) return
            val micros = ((event.timestamp - started) / 1000).toInt()
            send?.invoke("PadMotion", JSONObject().put("id", pad.id).put("timestamp_us", micros.toLong() and 0xffffffffL)
                .put("gyro", JSONArray(event.values.copyOf(3).map(Float::toDouble)))
                .put("accel", JSONArray(accel.map(Float::toDouble))))
        }

        override fun onAccuracyChanged(sensor: Sensor, accuracy: Int) {}
    }

    companion object {
        const val SONY = 0x054C
        const val DUALSENSE = 0x0CE6
        const val DUALSENSE_EDGE = 0x0DF2
        /** Pressing the touchpad down, in the core's `pad_buttons` */
        const val TOUCHPAD = 1 shl 15

        /** Android key codes and their `pad_buttons` bit; L2 and R2 become full triggers. */
        val buttons = mapOf(
            KeyEvent.KEYCODE_BUTTON_A to 0, KeyEvent.KEYCODE_BUTTON_B to 1, KeyEvent.KEYCODE_BUTTON_X to 2,
            KeyEvent.KEYCODE_BUTTON_Y to 3, KeyEvent.KEYCODE_BUTTON_L1 to 4, KeyEvent.KEYCODE_BUTTON_R1 to 5,
            KeyEvent.KEYCODE_BUTTON_SELECT to 6, KeyEvent.KEYCODE_BUTTON_START to 7, KeyEvent.KEYCODE_BUTTON_MODE to 8,
            KeyEvent.KEYCODE_BUTTON_THUMBL to 9, KeyEvent.KEYCODE_BUTTON_THUMBR to 10,
            KeyEvent.KEYCODE_DPAD_UP to 11, KeyEvent.KEYCODE_DPAD_DOWN to 12, KeyEvent.KEYCODE_DPAD_LEFT to 13,
            KeyEvent.KEYCODE_DPAD_RIGHT to 14, KeyEvent.KEYCODE_BUTTON_L2 to -1, KeyEvent.KEYCODE_BUTTON_R2 to -1,
        ).mapValues { (_, bit) -> if (bit < 0) 0 else 1 shl bit }

        fun isController(device: InputDevice): Boolean {
            val sources = device.sources
            return !device.isVirtual && (sources and InputDevice.SOURCE_GAMEPAD == InputDevice.SOURCE_GAMEPAD ||
                sources and InputDevice.SOURCE_JOYSTICK == InputDevice.SOURCE_JOYSTICK)
        }

        fun stick(value: Float): Int =
            if (!value.isFinite() || abs(value) <= 0.05f) 0 else (value.coerceIn(-1f, 1f) * 32767).toInt()

        /** A place on the touchpad as 0 to 65535 */
        fun touchpadPlace(value: Float, min: Float, max: Float): Int =
            if (max <= min || !value.isFinite()) 0 else ((value - min) / (max - min) * 65535).coerceIn(0f, 65535f).toInt()

        fun touchpadJson(id: Int, fingers: List<Pair<Int, Int>?>): JSONObject = JSONObject().put("id", id)
            .put("fingers", JSONArray(fingers.map { it?.let { (x, y) -> JSONArray(listOf(x, y)) } ?: JSONObject.NULL }))

        fun trigger(value: Float): Int = if (!value.isFinite() || value <= 0.02f) 0 else (value.coerceAtMost(1f) * 255).toInt()

        /** The player number the five lights show, as the host's kernel sets them for players 1 to 4. */
        fun playerIndex(lights: Int): Int = when (lights) { 0x04 -> 1; 0x0A -> 2; 0x15 -> 3; 0x1B -> 4; else -> 0 }

        private fun flag(value: Int, bit: Int, on: Boolean) = if (on) value or bit else value and bit.inv()

        private inline fun JSONArray.forEachObject(action: (JSONObject) -> Unit) {
            for (i in 0 until length()) optJSONObject(i)?.let(action)
        }
    }
}
