package dev.streetlight.android

import java.nio.ByteBuffer

/** Split Annex-B access units while retaining zero-copy ranges for frame data. */
internal object AnnexB {
    data class Nal(val start: Int, val header: Int, val end: Int, val type: Int)

    fun units(data: ByteBuffer, codec: VideoCodec): List<Nal> {
        val list = ArrayList<Nal>(8)
        val end = data.limit()
        var zeros = 0
        var start = -1
        var header = -1
        fun closeNal(last: Int) {
            if (header < 0 || last - header < codec.headerBytes) return
            val first = data.get(header).toInt()
            if (first and 0x80 != 0) return
            if (codec == VideoCodec.HEVC && data.get(header + 1).toInt() and 7 == 0) return
            val type = if (codec == VideoCodec.HEVC) (first ushr 1) and 63 else first and 31
            list += Nal(start, header, last, type)
        }
        var i = data.position()
        while (i < end) {
            when (data.get(i).toInt() and 255) {
                0 -> zeros++
                1 -> {
                    if (zeros >= 2) {
                        closeNal(i - zeros)
                        start = i - minOf(zeros, 3)
                        header = i + 1
                    }
                    zeros = 0
                }
                else -> zeros = 0
            }
            i++
        }
        closeNal(end - zeros)
        return list
    }

    class Configuration(private val codec: VideoCodec) {
        private val sets = mutableMapOf<Int, ByteArray>()

        /** Returns true when previously installed decoder parameters have changed. */
        fun update(data: ByteBuffer, units: List<Nal>): Boolean {
            var changed = false
            for (type in codec.parameterTypes) {
                val unit = units.lastOrNull { it.type == type } ?: continue
                val size = unit.end - unit.header
                require(size in codec.headerBytes..16_384) { "Invalid ${codec.label} parameter set" }
                val current = ByteArray(4 + size).apply {
                    this[3] = 1
                    val bytes = data.duplicate()
                    bytes.position(unit.header)
                    bytes.get(this, 4, size)
                }
                val previous = sets.put(type, current)
                if (previous != null && !current.contentEquals(previous)) changed = true
            }
            return changed
        }

        fun codecBuffers(): List<ByteBuffer>? {
            val ordered = codec.parameterTypes.map { sets[it] ?: return null }
            if (codec != VideoCodec.HEVC) return ordered.map { ByteBuffer.wrap(it) }
            // H.265 uses one Android codec initialization buffer in VPS/SPS/PPS order.
            return listOf(ByteBuffer.allocate(ordered.sumOf { it.size }).apply {
                ordered.forEach { put(it) }
                flip()
            })
        }
    }

    fun hasRandomAccess(codec: VideoCodec, units: List<Nal>): Boolean =
        units.any { it.type in codec.randomAccessTypes }

    fun withoutParameters(data: ByteBuffer, codec: VideoCodec, units: List<Nal>, output: ByteBuffer) {
        for (nal in units) {
            if (nal.type !in codec.parameterTypes) {
                val slice = data.duplicate()
                slice.position(nal.start)
                slice.limit(nal.end)
                output.put(slice)
            }
        }
    }
}
