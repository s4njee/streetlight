package dev.streetlight.android

import org.json.JSONArray
import org.json.JSONObject

/** Controllers as a game is to get them; the core does the swapping. */
internal enum class PadLayout(val wire: String, val label: String) {
    STANDARD("standard", "As they are"),
    BUTTONS("buttons", "Nintendo buttons (A with B, X with Y)"),
    STICKS("sticks", "Sticks swapped"),
    BOTH("both", "Both"),
}

/** What this device remembers for one game (GAME-12). Null is as for the desktop. */
internal data class GameSettings(
    val mode: VideoMode? = null,
    val quality: ViewerModel.Quality? = null,
    val codec: VideoCodec? = null,
    val pads: PadLayout = PadLayout.STANDARD,
) {
    fun json(): String = JSONObject().apply {
        mode?.let { put("size", JSONArray(listOf(it.width, it.height))).put("fps", it.fps) }
        quality?.let { put("bitrate_kbps", it.kbps) }
        codec?.let { put("codec", it.wire) }
        put("pads", pads.wire)
    }.toString()

    companion object {
        /** What this version doesn't offer reads as null. */
        fun parse(json: String): GameSettings {
            val all = JSONObject(json)
            val size = all.optJSONArray("size")
            return GameSettings(
                VideoMode.entries.firstOrNull { it.width == size?.optInt(0) && it.height == size.optInt(1) && it.fps == all.optInt("fps") },
                ViewerModel.Quality.entries.firstOrNull { it.kbps == all.optInt("bitrate_kbps") },
                VideoCodec.entries.firstOrNull { it.wire == all.optString("codec") },
                PadLayout.entries.firstOrNull { it.wire == all.optString("pads") } ?: PadLayout.STANDARD,
            )
        }
    }
}
