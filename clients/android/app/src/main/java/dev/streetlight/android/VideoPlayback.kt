package dev.streetlight.android

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.view.Surface
import org.json.JSONObject
import java.nio.ByteBuffer
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.LockSupport

internal data class VideoSpec(
    val generation: Long, val width: Int, val height: Int, val fps: Int, val codec: VideoCodec,
    val audio: Boolean, val control: Boolean,
    val clipboardRead: Boolean = false, val clipboardWrite: Boolean = false,
    val chat: Boolean = false,
    /** The host takes files from this device, and offers it files (DESK-4) */
    val fileReceive: Boolean = false, val fileSend: Boolean = false,
    /** The host's sound: 2, 6 (5.1) or 8 (7.1) channels */
    val audioChannels: Int = 2,
) {
    init {
        require(generation > 0 && width in 16..3840 && height in 16..2160 && fps in 1..60) { "Unsupported stream format" }
    }

    constructor(info: JSONObject) : this(info.getLong("generation"), info.getInt("width"),
        info.getInt("height"), info.getInt("fps"), VideoCodec.fromWire(info.getString("codec")),
        info.optInt("audio_channels") in AudioPlayback.LAYOUTS && info.optInt("audio_sample_rate") == 48_000 &&
            info.optJSONObject("permissions")?.optBoolean("audio") != false,
        info.optJSONObject("permissions")?.optBoolean("control") == true,
        info.optJSONObject("permissions")?.optBoolean("clipboard_read") == true,
        info.optJSONObject("permissions")?.optBoolean("clipboard_write") == true,
        info.optJSONObject("permissions")?.optBoolean("chat") == true,
        info.optJSONObject("permissions")?.optBoolean("file_receive") == true,
        info.optJSONObject("permissions")?.optBoolean("file_send") == true,
        info.optInt("audio_channels", 2)) {
        require(info.optString("color") in setOf("Sdr709", "Sdr601Full")) { "The host returned an unsupported color format." }
    }

    val label: String get() = "${width} × ${height} · ${fps} Hz · ${codec.label}"
}

internal data class VideoMetrics(
    val decoder: String? = null,
    val received: Int = 0,
    val submitted: Int = 0,
    val decoded: Int = 0,
    val presented: Int = 0,
    val errors: Int = 0,
    val firstFrameMs: Long = -1,
)

/** One owner for codec creation/drain/release. An old surface never runs alongside a new one. */
internal class VideoPlayback : AutoCloseable {
    private val worker = Executors.newSingleThreadExecutor { Thread(it, "Streetlight decode") }
    private val renderThread = HandlerThread("Streetlight present").apply { start() }
    private val renderCallbacks = Handler(renderThread.looper)
    private var active: AtomicBoolean? = null

    fun attach(session: NativeSession, spec: VideoSpec, surface: Surface, requestedAt: Long,
               metrics: (VideoMetrics) -> Unit, fail: (String) -> Unit) {
        detach()
        val live = AtomicBoolean(true)
        active = live
        worker.execute {
            val counters = Counters()
            try {
                if (live.get()) decode(session, spec, surface, requestedAt, live, counters, metrics)
            } catch (error: Exception) {
                if (live.get() && surface.isValid) {
                    counters.errors++
                    metrics(counters.snapshot())
                    fail(error.message ?: "Could not decode the desktop.")
                }
            }
        }
    }

    fun detach() {
        active?.set(false)
        active = null
    }

    override fun close() {
        detach()
        worker.shutdown()
        renderThread.quitSafely()
    }

    private class Counters {
        var decoder: String? = null
        var received = 0
        var submitted = 0
        var decoded = 0
        var errors = 0
        val presented = AtomicInteger()
        val first = AtomicLong(-1)
        fun snapshot() = VideoMetrics(decoder, received, submitted, decoded, presented.get(), errors, first.get())
    }

    private fun decode(session: NativeSession, spec: VideoSpec, surface: Surface, requestedAt: Long,
                       live: AtomicBoolean, counts: Counters, onMetrics: (VideoMetrics) -> Unit) {
        val reader = session.reader(spec.generation)
        val bufferInfo = MediaCodec.BufferInfo()
        var codec: MediaCodec? = null
        val configuration = AnnexB.Configuration(spec.codec)
        var pending: NativeSession.Packet? = null
        var pendingUnits: List<AnnexB.Nal>? = null
        var lastPts = 0L
        // When to show the frames in the decoder, by their time stamps (GAME-8)
        val due = HashMap<Long, Long>()
        var showAt = -1L
        var lastMetrics = 0L
        val now = SystemClock.elapsedRealtime()
        var lastPacketAt = now
        var lastIdr = now
        val options = HardwareVideo.decoders(spec.codec, spec.width, spec.height, spec.fps)
        check(options.isNotEmpty()) { "No hardware decoder supports ${spec.label}." }
        try {
            while (live.get() && surface.isValid) {
                var worked = false
                val time = SystemClock.elapsedRealtime()
                if (time - lastMetrics >= 500) {
                    onMetrics(counts.snapshot())
                    lastMetrics = time
                }
                if (pending == null) {
                    val packet = reader.poll()
                    if (packet != null) {
                        worked = true
                        counts.received++
                        showAt = if (packet.waitUs < 0) -1 else System.nanoTime() + packet.waitUs * 1000
                        lastPacketAt = time
                        if (packet.keyframeOrLost) {
                            val units = AnnexB.units(packet.bytes, spec.codec)
                            val changed = configuration.update(packet.bytes, units)
                            val randomAccess = AnnexB.hasRandomAccess(spec.codec, units)
                            if (changed && codec != null) {
                                val retired = codec
                                codec = null
                                retired.release()
                            }
                            val setup = if (codec == null && randomAccess) configuration.codecBuffers() else null
                            if (setup != null) {
                                codec = open(spec, surface, setup, options).also { opened ->
                                    counts.decoder = opened.name
                                    opened.setOnFrameRenderedListener({ _, _, _ ->
                                        if (live.get()) {
                                            counts.presented.incrementAndGet()
                                            counts.first.compareAndSet(-1, SystemClock.elapsedRealtime() - requestedAt)
                                        }
                                    }, renderCallbacks)
                                }
                            }
                            if (codec != null && randomAccess) {
                                pending = packet
                                pendingUnits = units
                            }
                        } else if (codec != null) {
                            pending = packet
                            pendingUnits = null
                        }
                    }
                }
                val decoder = codec
                if (decoder != null && live.get() && surface.isValid) {
                    val input = pending
                    if (input != null) {
                        val index = decoder.dequeueInputBuffer(0)
                        if (index >= 0) {
                            val out = checkNotNull(decoder.getInputBuffer(index))
                            check(input.bytes.remaining() <= out.capacity()) { "Video access unit exceeds hardware input capacity." }
                            out.clear()
                            val units = pendingUnits
                            if (units == null) out.put(input.bytes.duplicate())
                            else AnnexB.withoutParameters(input.bytes, spec.codec, units, out)
                            lastPts = maxOf(lastPts + 1, input.receiveUs)
                            if (due.size > 120) due.clear() // Frames the decoder never gave back
                            if (showAt >= 0) due[lastPts] = showAt
                            decoder.queueInputBuffer(index, 0, out.position(), lastPts,
                                if (input.keyframeOrLost) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0)
                            pending = null
                            pendingUnits = null
                            counts.submitted++
                            worked = true
                        }
                    }
                    // Bound the drain per iteration to keep stop and input responsive.
                    for (unused in 0 until 12) {
                        val index = decoder.dequeueOutputBuffer(bufferInfo, 0)
                        if (index >= 0) {
                            val render = live.get() && surface.isValid && bufferInfo.size != 0 &&
                                bufferInfo.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0
                            val showAtNs = due.remove(bufferInfo.presentationTimeUs)
                            if (render && showAtNs != null) decoder.releaseOutputBuffer(index, showAtNs)
                            else decoder.releaseOutputBuffer(index, render)
                            if (render) counts.decoded++
                            worked = true
                        } else if (index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                            decoder.setVideoScalingMode(MediaCodec.VIDEO_SCALING_MODE_SCALE_TO_FIT)
                            worked = true
                        } else break
                    }
                }
                if ((codec == null || time - lastPacketAt > 1800) && time - lastIdr > 1200) {
                    session.requestFrameFromDecodeWorker(spec.generation)
                    lastIdr = time
                }
                if (!worked) LockSupport.parkNanos(2_000_000)
            }
        } finally {
            codec?.release()
        }
    }

    private fun open(spec: VideoSpec, surface: Surface, setup: List<ByteBuffer>,
                     options: List<Pair<String, Boolean>>): MediaCodec {
        var cause: Exception? = null
        for ((name, lowLatency) in options) {
            for (low in if (lowLatency) listOf(true, false) else listOf(false)) {
                var opened: MediaCodec? = null
                try {
                    val format = MediaFormat.createVideoFormat(spec.codec.mime, spec.width, spec.height)
                    setup.forEachIndexed { index, data -> format.setByteBuffer("csd-$index", data.duplicate()) }
                    format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxOf(512 * 1024, spec.width * spec.height))
                    format.setInteger(MediaFormat.KEY_FRAME_RATE, spec.fps)
                    if (low && Build.VERSION.SDK_INT >= 30) format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    opened = MediaCodec.createByCodecName(name)
                    opened.configure(format, surface, null, 0)
                    opened.start()
                    return opened
                } catch (failure: Exception) {
                    cause = failure
                    opened?.let { runCatching { it.release() } }
                }
            }
        }
        throw IllegalStateException("Could not start hardware ${spec.codec.label} playback.", cause)
    }
}
