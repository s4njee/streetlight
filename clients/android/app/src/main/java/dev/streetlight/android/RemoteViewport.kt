package dev.streetlight.android

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Rect
import android.os.Build
import android.os.SystemClock
import android.app.Activity
import android.content.ClipDescription
import android.view.Choreographer
import android.view.DragEvent
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.PointerIcon
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewConfiguration
import android.view.ViewGroup
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.widget.ImageView
import android.widget.Toast
import org.json.JSONObject
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.roundToInt
import java.nio.ByteBuffer
import java.nio.ByteOrder

internal class RemoteViewport(context: Context, initialSpec: VideoSpec, private val model: ViewerModel) :
    ViewGroup(context) {
    private var spec = initialSpec
    private var geometry = RemoteGeometry(spec.width, spec.height)
    private val picture = SurfaceView(context)
    private var mask = model.displayMask()
    private val slop = ViewConfiguration.get(context).scaledTouchSlop
    private val wheelScale = 30f * resources.displayMetrics.density
    private var pictureReset = model.pictureReset
    private var wasControlling = false
    private val keyboard = RemoteKeyboard(this, object : RemoteKeyboard.Link {
        override val live get() = model.controlling
        override val typesText get() = model.typesText
        override fun key(code: Int, down: Boolean) = send("Key", "code" to code, "down" to down)
        override fun retype(old: String, new: String) = model.retype(spec.generation, old, new)
    })
    init { keyboard.onRelease = model::pauseControl }
    private var cursor: Point? = null
    private var pending: Pair<Int, Int>? = null
    private var sent: Pair<Int, Int>? = null
    private val buttons = mutableSetOf<String>()
    /** The host's pointer, drawn here so it moves without waiting for the picture (GAME-7) */
    private val pointer = ImageView(context).apply { scaleType = ImageView.ScaleType.FIT_XY; visibility = INVISIBLE }
    private val hostPointer = IntArray(7)
    private var pointerImage: PointerImage? = null
    private data class PointerImage(val shape: Int, val width: Int, val height: Int, val hotX: Int, val hotY: Int)
    /** A game on the host took the mouse: motion goes there as steps, without a place. */
    private var taken = false
    private var stepX = 0f
    private var stepY = 0f
    private var touchpadAt: Point? = null
    private val everyFrame = object : Choreographer.FrameCallback {
        override fun doFrame(now: Long) {
            followPointer()
            if (isAttachedToWindow) Choreographer.getInstance().postFrameCallback(this)
        }
    }
    private val contacts = mutableMapOf<Int, Contact>()
    private data class Contact(val id: Int, val position: Pair<Int, Int>)
    private val motion = Runnable { flushMotion() }
    private val longPress = Runnable {
        if (gesture == Gesture.One && validOrigin && model.controlling && !model.directTouch && mousePosition(cursor)) {
            gesture = Gesture.Drag
            button("Left", true)
        }
    }

    private enum class Gesture { None, One, Move, Drag, Two, Scroll, Pinch, TwoUp, Block }
    private var gesture = Gesture.None
    private var origin = Point(0f, 0f)
    private var prior = origin
    private var twinOrigin = origin
    private var initialSpan = 0f
    private var lastSpan = 0f
    private var startedAt = 0L
    private var validOrigin = false
    private var residualX = 0f
    private var residualY = 0f

    init {
        isFocusableInTouchMode = true
        contentDescription = "Remote desktop picture"
        // A file dragged here from another app goes to the host (DESK-4).
        setOnDragListener { _, event -> dragged(event) }
        clipChildren = true
        geometry.reset(model.actualPixels)
        picture.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        if (Build.VERSION.SDK_INT >= 34) picture.setSurfaceLifecycle(SurfaceView.SURFACE_LIFECYCLE_FOLLOWS_ATTACHMENT)
        picture.holder.setFixedSize(spec.width, spec.height)
        picture.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) = model.surfaceAttached(spec.generation, holder.surface)
            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) =
                model.surfaceAttached(spec.generation, holder.surface)
            override fun surfaceDestroyed(holder: SurfaceHolder) = model.surfaceDetached(spec.generation, holder.surface)
        })
        addView(picture)
        pointer.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        addView(pointer)
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        Choreographer.getInstance().postFrameCallback(everyFrame)
    }

    /** Draws the host's pointer, and takes this device's mouse while a game has the host's. */
    private fun followPointer() {
        val known = model.pointer(spec.generation, hostPointer)
        val (x, y, sourceWidth, sourceHeight, shape) = hostPointer
        val r = geometry.rect()
        val scaleX = r.width / sourceWidth.coerceAtLeast(1).toFloat()
        val scaleY = r.height / sourceHeight.coerceAtLeast(1).toFloat()
        val hostPoint = if (known && sourceWidth > 0 && x >= 0 && y >= 0) Point(r.left + x * scaleX, r.top + y * scaleY) else null
        val take = known && hostPointer[6] != 0 && model.mouseCanBeTaken
        if (take != taken) {
            taken = take
            stepX = 0f
            stepY = 0f
            pending = null
            sent = null
            if (!take && hostPoint != null) cursor = hostPoint
        }
        val capture = (take || (model.controllers.active && model.controllers.wantsPointer)) && hasWindowFocus()
        if (capture != hasPointerCapture()) {
            if (capture) { requestFocus(); requestPointerCapture() } else releasePointerCapture()
        }
        if (known && shape != 0 && shape != pointerImage?.shape) model.pointerImage(shape)?.let { bytes ->
            val head = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
            val image = PointerImage(shape, head.int, head.int, head.int, head.int)
            pointer.setImageBitmap(Bitmap.createBitmap(image.width, image.height, Bitmap.Config.ARGB_8888)
                .apply { copyPixelsFromBuffer(head.slice()) })
            pointerImage = image
        }
        val image = pointerImage
        val at = (if (model.controlling && !model.directTouch) cursor else null) ?: hostPoint
        val shown = known && hostPointer[5] != 0 && !taken && image?.shape == shape && at != null && geometry.visible(at)
        pointer.visibility = if (shown) VISIBLE else INVISIBLE
        if (shown) {
            val left = (at.x - image.hotX * scaleX).roundToInt()
            val top = (at.y - image.hotY * scaleY).roundToInt()
            pointer.layout(left, top, left + (image.width * scaleX).roundToInt().coerceAtLeast(1),
                top + (image.height * scaleY).roundToInt().coerceAtLeast(1))
        }
    }

    /** Over the picture the host's pointer stands in for Android's. */
    override fun onResolvePointerIcon(event: MotionEvent, pointerIndex: Int): PointerIcon? =
        if (model.controlling && pointerImage != null && mapped(Point(event.getX(pointerIndex), event.getY(pointerIndex))) != null)
            PointerIcon.getSystemIcon(context, PointerIcon.TYPE_NULL)
        else super.onResolvePointerIcon(event, pointerIndex)

    /** Moves the game's mouse by this many of the host's pixels, keeping what's left of one. */
    private fun step(dx: Float, dy: Float) {
        stepX += dx
        stepY += dy
        val (x, y) = stepX.toInt() to stepY.toInt()
        if ((x != 0 || y != 0) && send("MouseMove", "dx" to x, "dy" to y)) {
            stepX -= x
            stepY -= y
        }
    }

    /** The mouse, a trackpad or a DualSense's touchpad while this view has Android's pointer */
    override fun onCapturedPointerEvent(event: MotionEvent): Boolean {
        if (model.controllers.touchpad(event)) return true
        if (!taken || !model.controlling) return false
        if (event.isFromSource(InputDevice.SOURCE_TOUCHPAD)) {
            // A captured trackpad says where its first finger is, not how far it went.
            val at = Point(event.x, event.y)
            val from = touchpadAt
            touchpadAt = if (event.actionMasked == MotionEvent.ACTION_MOVE || event.actionMasked == MotionEvent.ACTION_DOWN) at else null
            if (event.actionMasked == MotionEvent.ACTION_MOVE && from != null) step(at.x - from.x, at.y - from.y)
        } else if (event.actionMasked == MotionEvent.ACTION_MOVE || event.actionMasked == MotionEvent.ACTION_HOVER_MOVE) {
            var (dx, dy) = event.x to event.y
            for (i in 0 until event.historySize) { dx += event.getHistoricalX(i); dy += event.getHistoricalY(i) }
            step(dx, dy)
        } else if (event.actionMasked == MotionEvent.ACTION_SCROLL) scroll(
            (event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120).toInt(), (event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120).toInt())
        for ((bit, name) in mouseButtons) button(name, event.buttonState and bit != 0)
        return true
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        model.pictureResized(w, h)
    }

    fun sync(next: VideoSpec = spec) {
        // A new stream, or the same one on a resized monitor (DESK-2)
        if (next.generation != spec.generation || next.width != spec.width || next.height != spec.height) {
            val resized = next.width != spec.width || next.height != spec.height
            spec = next
            geometry = RemoteGeometry(next.width, next.height).apply {
                resize(this@RemoteViewport.width, this@RemoteViewport.height)
                reset(model.actualPixels)
            }
            mask = model.displayMask()
            resetInput()
            if (resized) picture.holder.setFixedSize(next.width, next.height)
            requestLayout()
            if (picture.holder.surface.isValid) model.surfaceAttached(spec.generation, picture.holder.surface)
        }
        if (pictureReset != model.pictureReset) {
            pictureReset = model.pictureReset
            geometry.reset(model.actualPixels)
            cursor = null
            requestLayout()
        }
        if (model.controlling == wasControlling) return
        wasControlling = model.controlling
        if (wasControlling) requestFocus()
        else resetInput()
    }

    private fun resetInput() {
        removeCallbacks(motion)
        removeCallbacks(longPress)
        touchpadAt = null
        pending = null
        sent = null
        cursor = null
        buttons.clear()
        contacts.clear()
        gesture = Gesture.None
        residualX = 0f
        residualY = 0f
        keyboard.reset()
    }

    override fun onFocusChanged(gainFocus: Boolean, direction: Int, previouslyFocusedRect: Rect?) {
        super.onFocusChanged(gainFocus, direction, previouslyFocusedRect)
        if (!gainFocus) {
            model.pauseControl()
            resetInput()
        }
    }

    override fun onDetachedFromWindow() {
        Choreographer.getInstance().removeFrameCallback(everyFrame)
        model.pauseControl()
        resetInput()
        super.onDetachedFromWindow()
    }

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val w = MeasureSpec.getSize(widthMeasureSpec)
        val h = MeasureSpec.getSize(heightMeasureSpec)
        setMeasuredDimension(w, h)
        geometry.resize(w, h)
        val r = geometry.rect()
        picture.measure(MeasureSpec.makeMeasureSpec(r.width, MeasureSpec.EXACTLY),
            MeasureSpec.makeMeasureSpec(r.height, MeasureSpec.EXACTLY))
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        val r = geometry.rect()
        picture.layout(r.left, r.top, r.right, r.bottom)
        picture.clipBounds = Rect((-r.left).coerceAtLeast(0), (-r.top).coerceAtLeast(0),
            (width - r.left).coerceIn(0, r.width), (height - r.top).coerceIn(0, r.height))
        if (changed) postOnAnimation {
            if (isAttachedToWindow && picture.holder.surface.isValid)
                model.surfaceAttached(spec.generation, picture.holder.surface)
        }
    }

    private fun send(type: String, vararg fields: Pair<String, Any>): Boolean {
        val payload = JSONObject()
        fields.forEach { (name, value) -> payload.put(name, value) }
        return model.input(spec.generation, type, payload)
    }

    private fun mapped(point: Point?) = point?.let(geometry::wire)?.takeIf { mask.allows(it.first, it.second) }
    private fun mousePosition(point: Point?, immediate: Boolean = true): Boolean {
        if (taken) return true
        val position = mapped(point) ?: return false
        pending = position
        removeCallbacks(motion)
        if (immediate) flushMotion() else postOnAnimation(motion)
        return true
    }

    private fun flushMotion() {
        val next = pending ?: return
        pending = null
        if (next != sent && send("MouseAbs", "x" to next.first, "y" to next.second)) sent = next
    }

    private fun button(name: String, down: Boolean) {
        flushMotion()
        if ((name in buttons) == down) return
        if (send("MouseButton", "button" to name, "down" to down)) {
            if (down) buttons.add(name) else buttons.remove(name)
        }
    }

    private fun click(name: String) {
        if (!mousePosition(cursor)) return
        if (name !in buttons) {
            button(name, true)
            button(name, false)
        }
    }

    private fun scroll(dx: Int, dy: Int) {
        if (dx != 0 || dy != 0) {
            flushMotion()
            send("Scroll", "dx" to dx, "dy" to dy)
        }
    }

    private fun mouse(event: MotionEvent): Boolean {
        if (!model.controlling) return false
        val point = Point(event.x, event.y)
        val inside = mapped(point) != null
        if (inside) cursor = point
        when (event.actionMasked) {
            MotionEvent.ACTION_HOVER_MOVE, MotionEvent.ACTION_MOVE -> mousePosition(point, false)
            MotionEvent.ACTION_SCROLL -> if (mousePosition(point)) scroll(
                (event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120).toInt(),
                (event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120).toInt())
            MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE,
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP -> {
                val down = event.actionMasked in listOf(MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_DOWN)
                val action = event.actionButton
                val id = if (action != 0) action else if (down && event.buttonState != 0) event.buttonState
                    else MotionEvent.BUTTON_PRIMARY
                if (inside) mousePosition(point)
                for ((bit, name) in mouseButtons) {
                    if (id and bit != 0 && (!down || inside)) button(name, down)
                }
            }
            MotionEvent.ACTION_CANCEL -> {
                model.pauseControl()
                resetInput()
            }
            else -> return false
        }
        return true
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean =
        (event.isFromSource(InputDevice.SOURCE_MOUSE) && mouse(event)) || super.onGenericMotionEvent(event)

    private fun touchContact(event: MotionEvent, index: Int, phase: String) {
        val pointer = event.getPointerId(index)
        val p = mapped(Point(event.getX(index), event.getY(index)))
        val contact = contacts[pointer]
        if (phase == "Down" && (p == null || contact != null)) return
        if (phase != "Down" && contact == null) return
        val coords = p ?: if (phase == "Up") contact?.position else null
        if (coords == null || (phase == "Move" && coords == contact?.position)) return
        val id = contact?.id ?: (0..9).firstOrNull { n -> contacts.values.none { it.id == n } } ?: return
        if (send("Touch", "id" to id, "phase" to phase, "x" to coords.first, "y" to coords.second)) {
            if (phase == "Up") contacts.remove(pointer)
            else contacts[pointer] = Contact(id, coords)
        }
    }

    override fun onHoverEvent(event: MotionEvent): Boolean =
        (isPen(event) && pen(event)) || super.onHoverEvent(event)

    private fun isPen(event: MotionEvent) = model.controlling && model.takesPen &&
        event.getToolType(0).let { it == MotionEvent.TOOL_TYPE_STYLUS || it == MotionEvent.TOOL_TYPE_ERASER }

    private fun pen(event: MotionEvent): Boolean {
        val action = event.actionMasked
        val touching = action == MotionEvent.ACTION_DOWN || action == MotionEvent.ACTION_MOVE
        val near = touching || action == MotionEvent.ACTION_HOVER_ENTER || action == MotionEvent.ACTION_HOVER_MOVE
        if (action == MotionEvent.ACTION_DOWN) parent.requestDisallowInterceptTouchEvent(true)
        if (!near) {
            // A pen that stays near hovers again at once.
            if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL || action == MotionEvent.ACTION_HOVER_EXIT)
                sendPen(PenSample(0f, 0f, 0f, 0f, 0f), near = false, touching = false, event)
            return true
        }
        for (i in 0 until event.historySize) sendPen(PenSample(event.getHistoricalX(i), event.getHistoricalY(i), event.getHistoricalPressure(i),
            event.getHistoricalAxisValue(MotionEvent.AXIS_TILT, i), event.getHistoricalOrientation(i)), true, touching, event)
        sendPen(PenSample(event.x, event.y, event.pressure, event.getAxisValue(MotionEvent.AXIS_TILT), event.orientation), true, touching, event)
        return true
    }

    private fun sendPen(sample: PenSample, near: Boolean, touching: Boolean, event: MotionEvent) {
        val position = if (near) mapped(geometry.clampToPicture(Point(sample.x, sample.y))) ?: return else 0 to 0
        val (tiltX, tiltY) = sample.tilt()
        send("Pen", "x" to position.first, "y" to position.second,
            "pressure" to if (touching) (sample.pressure.coerceIn(0f, 1f) * 65535).toInt() else 0,
            "tilt_x" to tiltX, "tilt_y" to tiltY, "near" to near, "touching" to touching,
            "eraser" to (event.getToolType(0) == MotionEvent.TOOL_TYPE_ERASER),
            "button" to (event.buttonState and MotionEvent.BUTTON_STYLUS_PRIMARY != 0),
            "button2" to (event.buttonState and MotionEvent.BUTTON_STYLUS_SECONDARY != 0))
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (isPen(event)) return pen(event)
        if (event.isFromSource(InputDevice.SOURCE_MOUSE) || event.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE)
            return mouse(event)
        if (event.actionMasked == MotionEvent.ACTION_CANCEL) {
            model.pauseControl()
            resetInput()
            return true
        }
        if (model.controlling && model.directTouch) {
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> touchContact(event, event.actionIndex, "Down")
                MotionEvent.ACTION_MOVE -> repeat(event.pointerCount) { touchContact(event, it, "Move") }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> touchContact(event, event.actionIndex, "Up")
            }
            return true
        }
        return trackpad(event)
    }

    private fun trackpad(event: MotionEvent): Boolean {
        val p = Point(event.x, event.y)
        val remote = model.controlling
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                parent.requestDisallowInterceptTouchEvent(true)
                origin = p
                prior = p
                startedAt = event.eventTime
                gesture = Gesture.One
                validOrigin = mapped(p) != null
                if (remote && validOrigin) {
                    cursor = cursor?.takeIf { mapped(it) != null } ?: p
                    postDelayed(longPress, ViewConfiguration.getLongPressTimeout().toLong())
                }
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                removeCallbacks(longPress)
                if (event.pointerCount == 2) {
                    if (gesture == Gesture.Drag) button("Left", false)
                    gesture = Gesture.Two
                    twinOrigin = midpoint(event)
                    prior = twinOrigin
                    initialSpan = span(event)
                    lastSpan = initialSpan
                    residualX = 0f
                    residualY = 0f
                } else gesture = Gesture.Block
            }
            MotionEvent.ACTION_MOVE -> {
                if (event.pointerCount == 2 && (gesture == Gesture.Two || gesture == Gesture.Scroll || gesture == Gesture.Pinch)) {
                    val center = midpoint(event)
                    val size = span(event)
                    val dx = center.x - prior.x
                    val dy = center.y - prior.y
                    if (gesture == Gesture.Two) {
                        if (abs(size - initialSpan) > slop * 1.5f) gesture = Gesture.Pinch
                        else if (hypot(center.x - twinOrigin.x, center.y - twinOrigin.y) > slop)
                            gesture = if (remote) Gesture.Scroll else Gesture.Pinch
                    }
                    if (gesture == Gesture.Pinch) {
                        geometry.zoom(size / lastSpan.coerceAtLeast(1f), prior, dx, dy)
                        requestLayout()
                    } else if (gesture == Gesture.Scroll && validOrigin && mousePosition(cursor)) {
                        residualX += dx / wheelScale
                        residualY += dy / wheelScale
                        val x = residualX.toInt()
                        val y = residualY.toInt()
                        scroll(-x * 120, y * 120)
                        residualX -= x
                        residualY -= y
                    }
                    prior = center
                    lastSpan = size
                } else if (event.pointerCount == 1 && gesture in listOf(Gesture.One, Gesture.Move, Gesture.Drag)) {
                    if (gesture == Gesture.One && hypot(p.x - origin.x, p.y - origin.y) > slop) {
                        removeCallbacks(longPress)
                        gesture = Gesture.Move
                    }
                    if (gesture != Gesture.One) {
                        val dx = p.x - prior.x
                        val dy = p.y - prior.y
                        if (remote && validOrigin && taken) {
                            step(dx * spec.width / geometry.rect().width, dy * spec.height / geometry.rect().height)
                        } else if (remote && validOrigin) {
                            val last = cursor ?: geometry.center()
                            cursor = geometry.clampToPicture(Point(last.x + dx, last.y + dy))
                            mousePosition(cursor, false)
                        } else if (!remote) {
                            geometry.pan(dx, dy)
                            requestLayout()
                        }
                    }
                    prior = p
                } else if (gesture == Gesture.TwoUp && hypot(p.x - prior.x, p.y - prior.y) > slop) {
                    gesture = Gesture.Block
                }
            }
            MotionEvent.ACTION_POINTER_UP -> {
                if (gesture == Gesture.Two && event.pointerCount == 2) {
                    gesture = Gesture.TwoUp
                    val index = 1 - event.actionIndex
                    prior = Point(event.getX(index), event.getY(index))
                } else gesture = Gesture.Block
            }
            MotionEvent.ACTION_UP -> {
                removeCallbacks(longPress)
                if (remote && validOrigin) when (gesture) {
                    Gesture.One -> if (event.eventTime - startedAt < ViewConfiguration.getLongPressTimeout()) click("Left")
                    Gesture.TwoUp -> if (event.eventTime - startedAt < ViewConfiguration.getLongPressTimeout()) click("Right")
                    Gesture.Drag -> button("Left", false)
                    else -> Unit
                }
                gesture = Gesture.None
                parent.requestDisallowInterceptTouchEvent(false)
            }
        }
        return true
    }

    private fun midpoint(e: MotionEvent) = Point((e.x + e.getX(1)) / 2, (e.y + e.getY(1)) / 2)
    private fun span(e: MotionEvent) = hypot(e.x - e.getX(1), e.y - e.getY(1))

    fun toggleModifier(code: Int) = keyboard.toggleModifier(code)
    fun shortcut(code: Int, modifier: Int? = null) = keyboard.shortcut(code, modifier)
    fun showKeyboard() = keyboard.show()
    val nextModifiers get() = keyboard.nextModifiers

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean = keyboard.pressed(event) || super.onKeyDown(keyCode, event)
    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean = keyboard.released(event) || super.onKeyUp(keyCode, event)
    override fun onCheckIsTextEditor(): Boolean = keyboard.typing
    override fun onCreateInputConnection(outAttrs: EditorInfo): BaseInputConnection? = keyboard.connection(outAttrs)

    companion object {
        private val mouseButtons = listOf(
            MotionEvent.BUTTON_PRIMARY to "Left", MotionEvent.BUTTON_SECONDARY to "Right",
            MotionEvent.BUTTON_TERTIARY to "Middle", MotionEvent.BUTTON_BACK to "Back",
            MotionEvent.BUTTON_FORWARD to "Forward",
        )
    }

    private fun dragged(event: DragEvent): Boolean = when (event.action) {
        DragEvent.ACTION_DRAG_STARTED -> model.files.canSend && event.clipDescription?.let { description ->
            (0 until description.mimeTypeCount).any { description.getMimeType(it) != ClipDescription.MIMETYPE_TEXT_PLAIN }
        } == true
        DragEvent.ACTION_DROP -> {
            val clip = event.clipData
            val uri = (0 until (clip?.itemCount ?: 0)).firstNotNullOfOrNull { clip?.getItemAt(it)?.uri }
            val activity = context as? Activity
            val access = uri?.let { activity?.requestDragAndDropPermissions(event) }
            if (uri == null || access == null) false else {
                model.files.send(uri) { access.release() }
                if ((clip?.itemCount ?: 0) > 1)
                    Toast.makeText(context, "Sending the first file: drop one at a time.", Toast.LENGTH_SHORT).show()
                true
            }
        }
        else -> true
    }
}
