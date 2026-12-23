package dev.streetlight.android

import org.json.JSONObject

/**
 * The viewers of a stream (DESK-6), as the host says: the one in control first, then those
 * watching in the order they came. Asks show only to the viewer in control.
 */
internal data class ViewerRoom(val viewers: List<Viewer>, val asking: List<Ask>, val waiting: Boolean, val play: Play? = null) {
    /** [you]: this device; [recording]: it saves the stream (DESK-15); [playing], [asksToPlay]: it
     * watches, and plays with its own controllers or asks to (GAME-13) */
    data class Viewer(val id: Long, val name: String, val control: Boolean, val you: Boolean, val recording: Boolean = false,
                      val playing: Boolean = false, val asksToPlay: Boolean = false)
    /** What this device may do about playing; null on hosts that take controllers from one viewer.
     * [allowed]: the host lets it use controllers */
    data class Play(val you: Boolean, val waiting: Boolean, val allowed: Boolean)
    /** [control]: it asks for control; otherwise to watch */
    data class Ask(val id: Long, val name: String, val control: Boolean)

    val inControl get() = viewers.any { it.you && it.control }
    /** This device watches, and its controllers play */
    val playsAlong get() = !inControl && play?.you == true
    val askingToPlay get() = if (inControl) viewers.filter { it.asksToPlay } else emptyList()
    val controller get() = viewers.firstOrNull { it.control }

    companion object {
        /** More than one viewer, in the host's capabilities */
        const val CAPABILITY = 24

        fun parse(json: String): ViewerRoom = parse(JSONObject(json))

        fun parse(json: JSONObject): ViewerRoom {
            val viewers = json.optJSONArray("viewers")
            val asking = json.optJSONArray("asking")
            return ViewerRoom(
                (0 until (viewers?.length() ?: 0)).map { viewers!!.getJSONObject(it) }.map {
                    Viewer(it.getLong("id"), it.getString("name"), it.optBoolean("control"), it.optBoolean("you"), it.optBoolean("recording"),
                        it.optBoolean("playing"), it.optBoolean("asks_to_play"))
                },
                (0 until (asking?.length() ?: 0)).map { asking!!.getJSONObject(it) }.map {
                    Ask(it.getLong("id"), it.getString("name"), it.optBoolean("control"))
                },
                json.optBoolean("waiting"),
                json.optJSONObject("play")?.let { Play(it.optBoolean("you"), it.optBoolean("waiting"), it.optBoolean("allowed")) },
            )
        }
    }
}
