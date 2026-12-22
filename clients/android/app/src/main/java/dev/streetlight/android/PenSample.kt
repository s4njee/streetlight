package dev.streetlight.android

import kotlin.math.PI
import kotlin.math.atan
import kotlin.math.cos
import kotlin.math.roundToInt
import kotlin.math.sin
import kotlin.math.tan

/** One reading of a pen: Android gives its tilt from upright and where its tip points, both in radians. */
internal data class PenSample(val x: Float, val y: Float, val pressure: Float, val tilt: Float, val orientation: Float) {
    /** Degrees its top leans to the right, and towards the viewer, as a drawing tablet has them */
    fun tilt(): Pair<Int, Int> {
        val lean = tan(tilt.toDouble().coerceIn(0.0, PI / 2 - 0.01))
        fun degrees(part: Double) = Math.toDegrees(atan(part * lean)).roundToInt()
        return degrees(-sin(orientation.toDouble())) to degrees(cos(orientation.toDouble()))
    }
}
