package dev.streetlight.android

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONObject
import org.json.JSONTokener

internal data class ChatLine(val id: Long, val fromHost: Boolean, val text: String)

internal sealed interface ChatUpdate {
    data class Page(val lines: List<ChatLine>) : ChatUpdate
    data object Posted : ChatUpdate
    data object Closed : ChatUpdate
    data object InvalidText : ChatUpdate
    data object RateLimited : ChatUpdate

    companion object {
        const val CAPABILITY = 3
        const val MAX_BYTES = 2048

        fun accepts(text: String): Boolean = text.isNotBlank() && fits(text) &&
            text.all { !Character.isISOControl(it) || it == '\n' || it == '\t' }

        fun fits(text: String) = text.length <= MAX_BYTES && text.toByteArray(Charsets.UTF_8).size <= MAX_BYTES

        fun parse(json: String): ChatUpdate = when (val value = JSONTokener(json).nextValue()) {
            "Closed", "Denied" -> Closed
            "InvalidText" -> InvalidText
            "RateLimited" -> RateLimited
            is JSONObject -> if (value.has("Posted")) Posted else {
                val lines = value.getJSONArray("Page")
                Page(List(lines.length()) { idx ->
                    val line = lines.getJSONObject(idx)
                    ChatLine(line.getLong("id"), line.getString("author") == "Host", line.getString("text"))
                })
            }
            else -> error("Unexpected chat reply")
        }
    }
}

@Composable
internal fun SessionChatDialog(model: ViewerModel, generation: Long, dismiss: () -> Unit) {
    var lines by remember(generation) { mutableStateOf(emptyList<ChatLine>()) }
    var after by remember(generation) { mutableStateOf(0L) }
    var draft by remember(generation) { mutableStateOf("") }
    var status by remember(generation) { mutableStateOf<String?>(null) }
    var closed by remember(generation) { mutableStateOf(false) }
    var sending by remember(generation) { mutableStateOf(false) }
    val scroll = rememberLazyListState()
    val jobs = rememberCoroutineScope()
    fun closeChat() {
        closed = true
        lines = emptyList()
        draft = ""
        status = "The host ended chat or revoked access."
    }
    LaunchedEffect(generation) {
        while (!closed) {
            try {
                val reply = model.queryChat(generation, after)
                if (!closed) when (reply) {
                    is ChatUpdate.Page -> if (reply.lines.isNotEmpty()) {
                        lines = (lines + reply.lines).takeLast(48)
                        after = reply.lines.last().id
                    }
                    ChatUpdate.Closed -> closeChat()
                    else -> Unit
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                if (!closed) status = "Chat is temporarily unavailable."
            }
            if (!closed) delay(750)
        }
    }
    LaunchedEffect(lines.lastOrNull()?.id) {
        if (lines.isNotEmpty()) scroll.scrollToItem(lines.lastIndex)
    }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text("Session chat") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Messages stay in this session. Chat does not control the host.")
                if (lines.isEmpty() && !closed) Text("No messages yet.")
                LazyColumn(state = scroll, modifier = Modifier.fillMaxWidth().heightIn(max = 140.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    items(lines, key = ChatLine::id) { line ->
                        Column {
                            Text(if (line.fromHost) "Host" else "You", style = MaterialTheme.typography.labelMedium)
                            Text(line.text)
                        }
                    }
                }
                if (!closed) OutlinedTextField(
                    value = draft,
                    onValueChange = { if (ChatUpdate.fits(it)) draft = it },
                    label = { Text("Message") }, modifier = Modifier.fillMaxWidth(), maxLines = 3, enabled = !sending,
                )
                status?.let {
                    Text(it, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                        style = MaterialTheme.typography.bodySmall)
                }
            }
        },
        confirmButton = {
            if (!closed) TextButton(enabled = !sending && ChatUpdate.accepts(draft), onClick = {
                val message = draft
                sending = true
                status = null
                jobs.launch {
                    try {
                        val reply = model.queryChat(generation, 0, message)
                        if (!closed) when (reply) {
                            ChatUpdate.Posted -> draft = ""
                            ChatUpdate.Closed -> closeChat()
                            ChatUpdate.RateLimited -> status = "Wait a moment before sending another message."
                            ChatUpdate.InvalidText -> status = "Enter a non-empty message up to 2 KiB."
                            else -> status = "Could not confirm delivery."
                        }
                    } catch (cancel: CancellationException) {
                        throw cancel
                    } catch (_: Exception) {
                        if (!closed) status = "Could not confirm delivery."
                    } finally {
                        sending = false
                    }
                }
            }) { Text("Send") }
        },
        dismissButton = { TextButton(onClick = dismiss) { Text("Close") } },
    )
}
