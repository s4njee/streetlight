package dev.streetlight.android

import android.view.KeyEvent

internal object RemoteKeys {
    const val SHIFT = 42
    const val CTRL = 29
    const val ALT = 56
    const val META = 125
    const val ESC = 1
    const val TAB = 15
    const val ENTER = 28
    const val DELETE = 14

    private val ascii = buildMap {
        val letters = listOf(30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44)
        letters.forEachIndexed { i, key ->
            put('a' + i, Stroke(key))
            put('A' + i, Stroke(key, true))
        }
        "1234567890-=[]\\;',./`".forEachIndexed { i, char ->
            val key = if (i < 12) i + 2 else listOf(26, 27, 43, 39, 40, 51, 52, 53, 41)[i - 12]
            put(char, Stroke(key))
            put("!@#$%^&*()_+{}|:\"<>?~"[i], Stroke(key, true))
        }
        put(' ', Stroke(57))
        put('\t', Stroke(TAB))
        put('\n', Stroke(ENTER))
        put('\r', Stroke(ENTER))
    }

    data class Stroke(val key: Int, val shift: Boolean = false)

    fun text(value: CharSequence): List<Stroke>? {
        if (value.length > 256) return null
        return value.map { ascii[it] ?: return null }
    }

    /** Ctrl+Alt+Shift+Z, which always lets go of the host (UX-5) */
    fun releasesControl(event: KeyEvent) =
        event.keyCode == KeyEvent.KEYCODE_Z && event.isCtrlPressed && event.isAltPressed && event.isShiftPressed

    fun physical(event: KeyEvent): Int? {
        // Always leave Android's system navigation/media events to Android.
        if (event.isSystem || event.keyCode == KeyEvent.KEYCODE_BACK) return null
        // For a hardware device, the Linux scan code preserves physical layout
        // (e.g. an ISO key or a Dvorak remap). The host applies its own layout.
        if (event.scanCode in 1..0x2ff && !event.isFromSource(android.view.InputDevice.SOURCE_GAMEPAD))
            return event.scanCode
        // Android can emit these logical keys without a scan code (e.g. IME actions).
        return when (event.keyCode) {
            KeyEvent.KEYCODE_ENTER -> ENTER
            KeyEvent.KEYCODE_DEL -> DELETE
            KeyEvent.KEYCODE_FORWARD_DEL -> 111
            KeyEvent.KEYCODE_ESCAPE -> ESC
            KeyEvent.KEYCODE_TAB -> TAB
            KeyEvent.KEYCODE_DPAD_CENTER -> 28 // a TV remote's OK
            KeyEvent.KEYCODE_DPAD_UP -> 103
            KeyEvent.KEYCODE_DPAD_DOWN -> 108
            KeyEvent.KEYCODE_DPAD_LEFT -> 105
            KeyEvent.KEYCODE_DPAD_RIGHT -> 106
            KeyEvent.KEYCODE_CTRL_LEFT -> CTRL
            KeyEvent.KEYCODE_CTRL_RIGHT -> 97
            KeyEvent.KEYCODE_ALT_LEFT -> ALT
            KeyEvent.KEYCODE_ALT_RIGHT -> 100
            KeyEvent.KEYCODE_SHIFT_LEFT -> SHIFT
            KeyEvent.KEYCODE_SHIFT_RIGHT -> 54
            KeyEvent.KEYCODE_META_LEFT -> META
            KeyEvent.KEYCODE_META_RIGHT -> 126
            else -> null
        }
    }
}
