package dev.streetlight.android

import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

internal data class Point(val x: Float, val y: Float)
internal data class VideoRect(val left: Int, val top: Int, val width: Int, val height: Int) {
    val right get() = left + width
    val bottom get() = top + height
}

internal data class DesktopRect(val x: Double, val y: Double, val width: Double, val height: Double) {
    init { require(width > 0 && height > 0) }
}

internal class DisplayMask(displays: List<DesktopRect>) {
    private val monitors = displays.toList()
    private val left = monitors.minOfOrNull { it.x } ?: 0.0
    private val top = monitors.minOfOrNull { it.y } ?: 0.0
    private val right = monitors.maxOfOrNull { it.x + it.width } ?: 1.0
    private val bottom = monitors.maxOfOrNull { it.y + it.height } ?: 1.0

    fun allows(x: Int, y: Int): Boolean {
        if (monitors.isEmpty()) return true
        val hx = left + (right - left - 1).coerceAtLeast(0.0) * x / 65535
        val hy = top + (bottom - top - 1).coerceAtLeast(0.0) * y / 65535
        return monitors.any { hx >= it.x && hx < it.x + it.width && hy >= it.y && hy < it.y + it.height }
    }
}

/** Geometry is in Android physical pixels. The view uses the same rect to lay
 * out its surface and to translate pointer positions into stream coordinates. */
internal class RemoteGeometry(private val videoWidth: Int, private val videoHeight: Int) {
    private var width = 1
    private var height = 1
    private var scaleOverride: Float? = null
    private var offset = Point(0f, 0f)
    private val fit get() = min(width / videoWidth.toFloat(), height / videoHeight.toFloat())
    private val scale get() = scaleOverride ?: fit

    fun resize(w: Int, h: Int) {
        if (w <= 0 || h <= 0) return
        if (w == width && h == height) return
        val old = rect()
        val x = (width / 2f - old.left) / old.width
        val y = (height / 2f - old.top) / old.height
        width = w
        height = h
        offset = if (scaleOverride != null) Point((.5f - x) * videoWidth * scale, (.5f - y) * videoHeight * scale)
            else Point(0f, 0f)
    }

    fun reset(actual: Boolean) {
        scaleOverride = if (actual) 1f else null
        offset = Point(0f, 0f)
    }

    fun rect(): VideoRect {
        val w = max(1, (videoWidth * scale).roundToInt())
        val h = max(1, (videoHeight * scale).roundToInt())
        val xMax = max(0f, (w - width) / 2f)
        val yMax = max(0f, (h - height) / 2f)
        offset = Point(offset.x.coerceIn(-xMax, xMax), offset.y.coerceIn(-yMax, yMax))
        return VideoRect(((width - w) / 2f + offset.x).roundToInt(),
            ((height - h) / 2f + offset.y).roundToInt(), w, h)
    }

    fun pan(dx: Float, dy: Float) {
        offset = Point(offset.x + dx, offset.y + dy)
    }

    fun zoom(factor: Float, focus: Point, panX: Float, panY: Float) {
        if (!factor.isFinite() || factor <= 0f) return
        val previous = rect()
        val x = (focus.x - previous.left) / previous.width
        val y = (focus.y - previous.top) / previous.height
        scaleOverride = (scale * factor).coerceIn(min(fit, 1f), max(fit, 1f) * 4)
        offset = Point(focus.x + panX - width / 2f + (.5f - x) * videoWidth * scale,
            focus.y + panY - height / 2f + (.5f - y) * videoHeight * scale)
    }

    fun visible(point: Point): Boolean {
        val r = rect()
        return point.x >= max(0, r.left) && point.x < min(width, r.right) &&
            point.y >= max(0, r.top) && point.y < min(height, r.bottom)
    }

    fun clampToPicture(point: Point): Point {
        val r = rect()
        return Point(point.x.coerceIn(max(0, r.left).toFloat(), (min(width, r.right) - 1).coerceAtLeast(0).toFloat()),
            point.y.coerceIn(max(0, r.top).toFloat(), (min(height, r.bottom) - 1).coerceAtLeast(0).toFloat()))
    }

    fun wire(point: Point): Pair<Int, Int>? {
        if (!visible(point)) return null
        val r = rect()
        fun axis(p: Float, start: Int, length: Int) =
            ((p - start) * 65535f / max(1, length - 1)).roundToInt().coerceIn(0, 65535)
        return axis(point.x, r.left, r.width) to axis(point.y, r.top, r.height)
    }

    fun center(): Point = Point(width / 2f, height / 2f)
}
