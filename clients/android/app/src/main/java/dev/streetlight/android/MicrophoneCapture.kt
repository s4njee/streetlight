package dev.streetlight.android

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import java.util.concurrent.atomic.AtomicBoolean

/**
 * This device's microphone, recorded for the PC (GAME-10): mono at 48 kHz, 10 ms at a time. Android's
 * voice source keeps the desktop's sound, from this device's own speaker, out of it.
 *
 * [push] says whether the host still takes the sound; once it doesn't, or the microphone fails, the
 * recording ends and [ended] is called, on the recording's thread.
 */
internal class MicrophoneCapture(private val push: (FloatArray, Int) -> Boolean, private val ended: () -> Unit) : AutoCloseable {
    private val running = AtomicBoolean(true)
    private val record = open()

    init {
        Thread({
            val pcm = FloatArray(480)
            while (running.get()) {
                val count = record.read(pcm, 0, pcm.size, AudioRecord.READ_BLOCKING)
                if (!running.get() || count < 0 || !push(pcm, count)) break
            }
            runCatching { record.stop() }
            record.release()
            if (running.getAndSet(false)) ended()
        }, "Streetlight microphone").start()
    }

    /** Its thread lets go of the microphone within 10 ms. */
    override fun close() { running.set(false) }

    private companion object {
        // The caller has asked for the permission; without it, Android's error is what this throws.
        @SuppressLint("MissingPermission")
        fun open(): AudioRecord {
            val format = AudioFormat.Builder().setSampleRate(48_000).setEncoding(AudioFormat.ENCODING_PCM_FLOAT)
                .setChannelMask(AudioFormat.CHANNEL_IN_MONO).build()
            val least = AudioRecord.getMinBufferSize(48_000, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_FLOAT)
            val record = AudioRecord.Builder().setAudioSource(MediaRecorder.AudioSource.VOICE_COMMUNICATION)
                .setAudioFormat(format).setBufferSizeInBytes(maxOf(least, 4 * 480 * 4)).build()
            try {
                record.startRecording()
                check(record.recordingState == AudioRecord.RECORDSTATE_RECORDING) { "The microphone is in use." }
            } catch (failure: Exception) {
                record.release()
                throw failure
            }
            return record
        }
    }
}
