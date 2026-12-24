package dev.streetlight.android

import android.text.InputType
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.Toast
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

/** Typing into the host from [view], on the screen's keyboard or a real one, with modifiers to hold for the next key. */
internal class RemoteKeyboard(private val view: View, private val link: Link) {
    interface Link {
        /** Input reaches the host now. */
        val live: Boolean
        val typesText: Boolean
        fun key(code: Int, down: Boolean): Boolean
        fun retype(old: String, new: String): Boolean
    }

    private var requested = false
    private val keys = mutableSetOf<Int>()
    /** Ctrl+Alt+Shift+Z lets go of the host, whatever has its keyboard (UX-5). */
    var onRelease: () -> Unit = {}
    var nextModifiers by mutableStateOf(emptySet<Int>())
        private set
    private val chordModifiers = mutableMapOf<Int, List<Int>>()

    /** The link has let go of every key. */
    fun reset() {
        keys.clear()
        nextModifiers = emptySet()
        chordModifiers.clear()
        if (requested) {
            requested = false
            view.context.getSystemService(InputMethodManager::class.java).hideSoftInputFromWindow(view.windowToken, 0)
        }
    }

    private fun key(code: Int, down: Boolean): Boolean {
        if (!link.live) return false
        if ((code in keys) == down) return true
        if (!link.key(code, down)) return false
        if (down) keys.add(code) else keys.remove(code)
        return true
    }

    private fun tapKey(code: Int) {
        if (code !in keys && key(code, true)) key(code, false)
    }

    fun toggleModifier(code: Int) {
        if (link.live && code in softModifiers) {
            nextModifiers = if (code in nextModifiers) nextModifiers - code else nextModifiers + code
        }
    }

    private fun acquireChord(extra: Int? = null): List<Int> {
        val wanted = nextModifiers + listOfNotNull(extra)
        nextModifiers = emptySet()
        return wanted.filter { it !in keys && key(it, true) }
    }

    fun shortcut(code: Int, modifier: Int? = null) {
        val acquired = acquireChord(modifier)
        tapKey(code)
        acquired.asReversed().forEach { key(it, false) }
    }

    fun pressed(event: KeyEvent): Boolean {
        if (link.live && RemoteKeys.releasesControl(event)) { onRelease(); return true }
        val code = RemoteKeys.physical(event)
        if (code != null && link.live) {
            if (event.repeatCount == 0 && code !in physicalModifiers && nextModifiers.isNotEmpty()) {
                chordModifiers[code] = acquireChord()
            }
            if (key(code, true)) return true
        }
        return false
    }

    fun released(event: KeyEvent): Boolean {
        val code = RemoteKeys.physical(event)
        if (code != null && link.live) {
            val handled = key(code, false)
            chordModifiers.remove(code)?.asReversed()?.forEach { key(it, false) }
            if (handled) return true
        }
        return false
    }

    fun show() {
        if (!link.live) return
        requested = true
        view.requestFocus()
        view.context.getSystemService(InputMethodManager::class.java).apply {
            restartInput(view)
            showSoftInput(view, InputMethodManager.SHOW_IMPLICIT)
        }
    }

    val typing get() = requested && link.live

    fun connection(outAttrs: EditorInfo): BaseInputConnection? {
        if (!typing) return null
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or
            if (link.typesText) InputType.TYPE_TEXT_FLAG_AUTO_CORRECT else InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or EditorInfo.IME_ACTION_DONE
        return object : BaseInputConnection(view, true) {
            /** The word the keyboard is composing, which the host has already */
            private var composed = ""

            /** False for a shortcut, such as Ctrl and a letter, which goes as keys. */
            private val asText get() = link.typesText && nextModifiers.isEmpty()

            override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
                if (!link.typesText) return super.setComposingText(text, newCursorPosition)
                if (!asText && composed.isEmpty()) {
                    val done = commitText(text, newCursorPosition)
                    view.context.getSystemService(InputMethodManager::class.java).restartInput(view)
                    return done
                }
                val word = text?.toString().orEmpty()
                if (!link.retype(composed, word)) return false
                composed = word
                return super.setComposingText(text, newCursorPosition)
            }

            override fun finishComposingText(): Boolean {
                composed = ""
                val done = super.finishComposingText()
                if (link.typesText) editable?.clear()
                return done
            }

            override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                if (!link.live || text == null) return false
                if (asText || composed.isNotEmpty()) {
                    val done = link.retype(composed, text.toString())
                    finishComposingText()
                    return done
                }
                val strokes = RemoteKeys.text(text)
                if (strokes == null) {
                    Toast.makeText(view.context, "This host accepts basic text here. Use a physical keyboard for its full layout.",
                        Toast.LENGTH_SHORT).show()
                } else {
                    for (stroke in strokes) shortcut(stroke.key, RemoteKeys.SHIFT.takeIf { stroke.shift })
                }
                super.finishComposingText()
                editable?.clear()
                return strokes != null
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                if (!link.live) return false
                if (editable?.isNotEmpty() == true) return super.deleteSurroundingText(beforeLength, afterLength)
                val before = beforeLength.coerceIn(0, 32)
                if (asText) link.retype("", "\b".repeat(before))
                else repeat(before) { shortcut(RemoteKeys.DELETE) }
                repeat(afterLength.coerceIn(0, 32)) { shortcut(111) }
                return true
            }

            override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int): Boolean =
                deleteSurroundingText(beforeLength, afterLength)

            override fun performEditorAction(actionCode: Int): Boolean {
                if (!link.live) return false
                shortcut(RemoteKeys.ENTER)
                return true
            }
        }
    }

    private companion object {
        val softModifiers = setOf(RemoteKeys.CTRL, RemoteKeys.ALT, RemoteKeys.SHIFT, RemoteKeys.META)
        val physicalModifiers = softModifiers + setOf(54, 97, 100, 126)
    }
}
