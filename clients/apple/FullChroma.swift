import CoreMedia
import Foundation
import VideoToolbox

/// Sharp text (DESK-5): whether this device decodes H.264 High 4:4:4, which keeps full colour
/// detail for text. Hardware decoders often don't, and VideoToolbox has no query for one profile,
/// so the answer comes from decoding one small picture of it.
enum FullChroma {
    static let decodes: Bool = decode(clip) == .decoded

    enum Outcome: Equatable { case decoded, noFormat, noSession, noPicture }

    /// One High 4:4:4 Predictive IDR from libx264, with its SPS and PPS, in Annex B: a flat 64 × 64
    /// picture, as VideoToolbox decodes nothing smaller.
    static let clip = Data(base64Encoded: "AAAAAWf0AAqRloQmwEQAAAMABAAAAwDyPEiagAAAAAFozg8ZIAAAAWWIhDokUAAQaYoAAgvRQABApk8nk9evXr169evXr16+")!

    /// Decodes the first picture of an Annex B H.264 clip with VideoToolbox.
    static func decode(_ clip: Data) -> Outcome {
        let units = annexB(clip)
        guard let sps = units.first(where: { $0.first.map { $0 & 0x1f } == 7 }),
              let pps = units.first(where: { $0.first.map { $0 & 0x1f } == 8 }),
              let idr = units.first(where: { $0.first.map { $0 & 0x1f } == 5 }) else { return .noFormat }
        var format: CMVideoFormatDescription?
        let described = sps.withUnsafeBufferPointer { s in
            pps.withUnsafeBufferPointer { p in
                var pointers = [s.baseAddress!, p.baseAddress!]
                var sizes = [s.count, p.count]
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator: kCFAllocatorDefault,
                    parameterSetCount: 2, parameterSetPointers: &pointers, parameterSetSizes: &sizes,
                    nalUnitHeaderLength: 4, formatDescriptionOut: &format)
            }
        }
        guard described == noErr, let format else { return .noFormat }
        var made: VTDecompressionSession?
        guard VTDecompressionSessionCreate(allocator: kCFAllocatorDefault, formatDescription: format,
                                           decoderSpecification: nil, imageBufferAttributes: nil,
                                           outputCallback: nil, decompressionSessionOut: &made) == noErr,
              let session = made else { return .noSession }
        defer { VTDecompressionSessionInvalidate(session) }
        var sample = withUnsafeBytes(of: UInt32(idr.count).bigEndian) { Array($0) } + idr
        var block: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(allocator: kCFAllocatorDefault, memoryBlock: nil,
                blockLength: sample.count, blockAllocator: kCFAllocatorDefault, customBlockSource: nil,
                offsetToData: 0, dataLength: sample.count, flags: kCMBlockBufferAssureMemoryNowFlag,
                blockBufferOut: &block) == noErr, let block,
              CMBlockBufferReplaceDataBytes(with: &sample, blockBuffer: block, offsetIntoDestination: 0,
                                            dataLength: sample.count) == noErr else { return .noPicture }
        var size = sample.count
        var buffer: CMSampleBuffer?
        guard CMSampleBufferCreateReady(allocator: kCFAllocatorDefault, dataBuffer: block, formatDescription: format,
                sampleCount: 1, sampleTimingEntryCount: 0, sampleTimingArray: nil, sampleSizeEntryCount: 1,
                sampleSizeArray: &size, sampleBufferOut: &buffer) == noErr, let buffer else { return .noPicture }
        final class Picture: @unchecked Sendable { var arrived = false }
        let picture = Picture()
        let status = VTDecompressionSessionDecodeFrame(session, sampleBuffer: buffer, flags: [], infoFlagsOut: nil) {
            status, _, image, _, _ in
            if status == noErr, image != nil { picture.arrived = true }
        }
        VTDecompressionSessionWaitForAsynchronousFrames(session)
        return status == noErr && picture.arrived ? .decoded : .noPicture
    }

    private static func annexB(_ data: Data) -> [[UInt8]] {
        let bytes = [UInt8](data)
        var units: [[UInt8]] = [], start = -1, i = 0
        func close(_ end: Int) {
            guard start >= 0 else { return }
            var end = end
            while end > start && bytes[end - 1] == 0 { end -= 1 }
            if end > start { units.append(Array(bytes[start..<end])) }
        }
        while i + 3 <= bytes.count {
            if bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 1 {
                close(i)
                i += 3
                start = i
            } else {
                i += 1
            }
        }
        close(bytes.count)
        return units
    }
}
