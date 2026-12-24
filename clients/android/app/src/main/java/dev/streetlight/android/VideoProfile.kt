package dev.streetlight.android

import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import org.json.JSONObject

internal enum class VideoCodec(
    val wire: String, val mime: String, val label: String, val headerBytes: Int,
    val parameterTypes: List<Int>, val randomAccessTypes: IntRange,
) {
    AVC("H264", MediaFormat.MIMETYPE_VIDEO_AVC, "H.264", 1, listOf(7, 8), 5..5),
    HEVC("Hevc", MediaFormat.MIMETYPE_VIDEO_HEVC, "HEVC", 2, listOf(32, 33, 34), 16..21),
    /** Sharp text (DESK-5): H.264 High 4:4:4, full colour detail for text, encoded on the host's CPU. */
    SHARP("H264444", MediaFormat.MIMETYPE_VIDEO_AVC, "Sharp text", 1, listOf(7, 8), 5..5);

    companion object {
        fun fromWire(name: String) = entries.firstOrNull { it.wire == name }
            ?: throw IllegalArgumentException("The host returned an unsupported video codec.")
    }
}

internal enum class VideoMode(val width: Int, val height: Int, val fps: Int, val label: String) {
    STANDARD(1280, 720, 30, "720p · 30 Hz"),
    SMOOTH(1920, 1080, 60, "1080p · 60 Hz");

    fun bitrate(base: Int) = if (this == SMOOTH) base * 3 / 2 else base

    /**
     * A monitor for the host in the shape of a picture [width] × [height] pixels, as large as this
     * mode plays: turned with the screen, so a desktop of its own stays sharp (DESK-2).
     */
    fun fit(width: Int, height: Int): Pair<Int, Int>? {
        if (width < 64 || height < 64) return null
        val long = maxOf(width, height).toDouble()
        val short = minOf(width, height).toDouble()
        val scale = minOf(1.0, this.width / long, this.height / short)
        val a = (long * scale).toInt() and 1.inv()
        val b = (short * scale).toInt() and 1.inv()
        return if (width >= height) a to b else b to a
    }
}

internal data class VideoProfile(val mode: VideoMode, val codec: VideoCodec) {
    val label get() = "${codec.label} · ${mode.label}"

    /** With [ownMonitor], the desktop on a monitor of its own of that size. */
    fun request(baseKbps: Int, ownMonitor: Pair<Int, Int>? = null) = JSONObject()
        .put("display", JSONObject().put("width", ownMonitor?.first ?: mode.width)
            .put("height", ownMonitor?.second ?: mode.height)
            .put("fps", mode.fps).put("scale", 1.0).put("virtual_display", ownMonitor != null))
        .put("codec", codec.wire).put("color", "Sdr709").put("bitrate_kbps", mode.bitrate(baseKbps))
        .put("fec_percent", 20).put("max_shard_bytes", 1200)
        // The host paces and repairs as the network needs (VIDEO-2, VIDEO-3).
        .put("pace_mbps", 0xFFFF_FFFFL).put("app", JSONObject.NULL)

    fun accepts(info: VideoSpec): Boolean =
        info.codec == codec && maxOf(info.width, info.height) <= mode.width &&
            minOf(info.width, info.height) <= mode.height && info.fps <= mode.fps

    companion object {
        fun candidates(supported: Set<VideoProfile>, mode: VideoMode, preferHevc: Boolean): List<VideoProfile> =
            candidates(supported, mode, if (preferHevc) VideoCodec.HEVC else VideoCodec.AVC)

        /** [preferred] first where it plays, then H.264, which every host and viewer share. */
        fun candidates(supported: Set<VideoProfile>, mode: VideoMode, preferred: VideoCodec): List<VideoProfile> {
            val requested = VideoProfile(mode, preferred)
            val avc = VideoProfile(mode, VideoCodec.AVC)
            val hevc = VideoProfile(mode, VideoCodec.HEVC)
            val standardAvc = VideoProfile(VideoMode.STANDARD, VideoCodec.AVC)
            val standardHevc = VideoProfile(VideoMode.STANDARD, VideoCodec.HEVC)
            val order = if (requested in supported) listOf(requested, avc, standardAvc)
                else listOf(avc, hevc, standardAvc)
            return (if (standardAvc in supported) order else order + standardHevc)
                .distinct().filter { it in supported }
        }
    }
}

internal object HardwareVideo {
    fun profiles(): Set<VideoProfile> {
        val info = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
        return buildSet {
            for (codec in VideoCodec.entries) for (mode in VideoMode.entries) {
                if (decoders(codec, mode.width, mode.height, mode.fps, info).isNotEmpty()) add(VideoProfile(mode, codec))
            }
        }
    }

    fun decoders(codec: VideoCodec, width: Int, height: Int, fps: Int,
                 codecs: Array<MediaCodecInfo> = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos): List<Pair<String, Boolean>> =
        codecs.mapNotNull { info ->
            if (info.isEncoder || !info.isHardwareAccelerated || info.isAlias || codec.mime !in info.supportedTypes)
                return@mapNotNull null
            val caps = runCatching { info.getCapabilitiesForType(codec.mime) }.getOrNull() ?: return@mapNotNull null
            if (codec == VideoCodec.HEVC && caps.profileLevels.none { it.profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain })
                return@mapNotNull null
            // Few phones decode 4:4:4; those that do list the profile.
            if (codec == VideoCodec.SHARP && caps.profileLevels.none { it.profile == MediaCodecInfo.CodecProfileLevel.AVCProfileHigh444 })
                return@mapNotNull null
            val fits = runCatching { caps.videoCapabilities?.areSizeAndRateSupported(width, height, fps.toDouble()) == true }
                .getOrDefault(false)
            if (!fits) return@mapNotNull null
            info.name to (Build.VERSION.SDK_INT >= 30 &&
                caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency))
        }.sortedByDescending { it.second }
}
