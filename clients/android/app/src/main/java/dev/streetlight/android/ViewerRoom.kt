package dev.streetlight.android

import org.json.JSONObject

/**
 * The viewers of a stream (DESK-6), as the host says: the one in control first, then those
 * watching in the order they came. Asks show only to the viewer in control.
 */
internal data class ViewerRoom(val viewers: List<Viewer>, val asking: List<Ask>, val waiting: Boolean) {
    /** [you]: this device; [recording]: it saves the stream (DESK-15) */
    data class Viewer(val id: Long, val name: String, val control: Boolean, val you: Boolean, val recording: Boolean = false)
    /** [control]: it asks for control; otherwise to watch */
    data class Ask(val id: Long, val name: String, val control: Boolean)

    val inControl get() = viewers.any { it.you && it.control }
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
                    Viewer(it.getLong("id"), it.getString("name"), it.optBoolean("control"), it.optBoolean("you"), it.optBoolean("recording"))
                },
                (0 until (asking?.length() ?: 0)).map { asking!!.getJSONObject(it) }.map {
                    Ask(it.getLong("id"), it.getString("name"), it.optBoolean("control"))
                },
                json.optBoolean("waiting"),
            )
        }
    }
}
