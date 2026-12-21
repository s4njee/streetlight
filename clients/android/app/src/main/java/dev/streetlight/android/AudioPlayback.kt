package dev.streetlight.android

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.media.AudioDeviceInfo
import android.os.Build
import android.os.SystemClock
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.locks.LockSupport

internal data class AudioMetrics(val samples: Long, val concealed: Int, val underruns: Int, val silent: Boolean)

internal class AudioPlayback(context: Context) : AutoCloseable {
    private val manager = context.getSystemService(AudioManager::class.java)
    private val worker = Executors.newSingleThreadExecutor { Thread(it, "Streetlight audio") }
    private var active: AtomicBoolean? = null
    private var focus: AudioFocusRequest? = null
    private val attributes = AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA)
        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build()

    fun attach(session: NativeSession, spec: VideoSpec, report: (AudioMetrics) -> Unit, issue: (String?) -> Unit) {
        detach()
        val audioManager = manager ?: run { issue("No Android audio output."); return }
        val live = AtomicBoolean(true)
        val audible = AtomicBoolean(false)
        val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(attributes)
            .setWillPauseWhenDucked(true)
            .setOnAudioFocusChangeListener { change ->
                if (live.get()) {
                    val hasFocus = change == AudioManager.AUDIOFOCUS_GAIN
                    audible.set(hasFocus)
                    issue(if (hasFocus) null else "Audio paused by Android.")
                }
            }
            .build()
        val granted = runCatching { audioManager.requestAudioFocus(request) }.getOrDefault(AudioManager.AUDIOFOCUS_REQUEST_FAILED)
        if (granted != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
            issue("Android did not grant audio focus.")
            return
        }
        focus = request
        active = live
        audible.set(true)
        worker.execute {
            try {
                play(session.pcmReader(spec.generation), spec.audioChannels, live, audible, report)
            } catch (failure: Exception) {
                if (live.get()) issue(failure.message ?: "Audio output unavailable.")
            }
        }
    }

    fun detach() {
        active?.set(false)
        active = null
        focus?.let { runCatching { manager?.abandonAudioFocusRequest(it) } }
        focus = null
    }

    override fun close() {
        detach()
        worker.shutdown()
    }

    private fun track(channels: Int): AudioTrack {
        val mask = mask(channels)
        val pcm = AudioFormat.Builder().setSampleRate(RATE).setChannelMask(mask)
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT).build()
        val minimum = AudioTrack.getMinBufferSize(RATE, mask, AudioFormat.ENCODING_PCM_16BIT)
        require(minimum > 0) { "48 kHz $channels-channel playback is unavailable." }
        return AudioTrack.Builder().setAudioAttributes(attributes).setAudioFormat(pcm)
            .setTransferMode(AudioTrack.MODE_STREAM).setBufferSizeInBytes(maxOf(minimum * 2, RATE * 2 * channels / 10))
            .build().also {
                if (it.state != AudioTrack.STATE_INITIALIZED) {
                    it.release()
                    error("Could not start Android audio output.")
                }
                if (Build.VERSION.SDK_INT >= 31) it.setStartThresholdInFrames(RATE * 30 / 1000)
            }
    }

    private fun play(reader: NativeSession.PcmReader, channels: Int, live: AtomicBoolean, audible: AtomicBoolean,
                     report: (AudioMetrics) -> Unit) {
        val frameBytes = 2 * channels
        var output = track(channels)
        var pending: NativeSession.Pcm? = null
        var played = 0L
        var primed = 0
        var concealed = 0
        var lastLoud = 0L
        var lastReport = 0L
        var underruns = 0
        var rebuildAfter = 0L
        try {
            while (live.get()) {
                val now = SystemClock.elapsedRealtime()
                if (!audible.get()) {
                    if (output.playState == AudioTrack.PLAYSTATE_PLAYING) {
                        output.pause()
                        output.flush()
                    }
                    primed = 0
                    pending = null
                    reader.read()
                    LockSupport.parkNanos(4_000_000)
                    continue
                }
                if (now - lastReport >= 500) {
                    report(AudioMetrics(played, concealed, underruns + output.underrunCount, now - lastLoud > 900))
                    lastReport = now
                }
                val packet = pending ?: reader.read()
                if (packet == null) {
                    LockSupport.parkNanos(3_000_000)
                    continue
                }
                val bytes = packet.bytes
                val count = output.write(bytes, bytes.remaining(), AudioTrack.WRITE_NON_BLOCKING)
                if (count == AudioTrack.ERROR_DEAD_OBJECT && now >= rebuildAfter) {
                    val replacement = track(channels)
                    underruns += output.underrunCount
                    output.release()
                    output = replacement
                    rebuildAfter = now + 1000
                    primed = 0
                    pending = null
                    continue
                }
                check(count >= 0) { "Android audio output failed ($count)." }
                played += count / frameBytes
                if (output.playState != AudioTrack.PLAYSTATE_PLAYING) {
                    primed += count
                    if (primed >= RATE * frameBytes * 25 / 1000 || count == 0 && primed > 0) output.play()
                }
                pending = if (bytes.hasRemaining()) packet else null
                if (pending == null) {
                    if (packet.concealed) concealed++
                    if (!packet.concealed && packet.peak > 12) lastLoud = now
                } else LockSupport.parkNanos(2_000_000)
            }
        } finally {
            runCatching { output.pause(); output.flush() }
            output.release()
        }
    }

    companion object {
        private const val RATE = 48_000
        /** The channel counts a host can send: stereo, 5.1 and 7.1 */
        val LAYOUTS = setOf(2, 6, 8)

        /** AudioTrack's masks, whose order is the stream's (FL FR FC LFE BL BR SL SR). */
        private fun mask(channels: Int) = when (channels) {
            6 -> AudioFormat.CHANNEL_OUT_5POINT1
            8 -> AudioFormat.CHANNEL_OUT_7POINT1_SURROUND
            else -> AudioFormat.CHANNEL_OUT_STEREO
        }

        /** The channels to ask a host for (GAME-9): what media plays on now, as with HDMI to a receiver. */
        fun channelsToAsk(context: Context): Int {
            val manager = context.getSystemService(AudioManager::class.java) ?: return 2
            if (Build.VERSION.SDK_INT < 33) return 2
            val media = AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build()
            val speakers = runCatching { manager.getAudioDevicesForAttributes(media) }.getOrDefault(emptyList())
                .maxOfOrNull { device: AudioDeviceInfo -> device.channelCounts.maxOrNull() ?: 2 } ?: 2
            val layout = layoutFor(speakers)
            return if (AudioTrack.getMinBufferSize(RATE, mask(layout), AudioFormat.ENCODING_PCM_16BIT) > 0) layout else 2
        }

        /** The most channels of stereo, 5.1 and 7.1 that `speakers` can play. */
        fun layoutFor(speakers: Int) = when {
            speakers >= 8 -> 8
            speakers >= 6 -> 6
            else -> 2
        }
    }
}
