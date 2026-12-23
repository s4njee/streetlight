import AVFoundation
import CoreMedia
import UIKit

/// Feeds compressed HEVC/H.264 access units straight into AVSampleBufferDisplayLayer,
/// which decodes on the hardware decoder and shows each frame immediately, with no added
/// buffering, or after the wait it came with (GAME-8).
final class VideoView: UIView {
    override class var layerClass: AnyClass { AVSampleBufferDisplayLayer.self }
    var displayLayer: AVSampleBufferDisplayLayer { layer as! AVSampleBufferDisplayLayer }

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .black
        displayLayer.videoGravity = .resizeAspect
        displayLayer.preventsDisplaySleepDuringVideoPlayback = true
    }

    required init?(coder: NSCoder) { fatalError() }

    private let refresh = RefreshRate()
    private var wanted: (FramePacing, Int)?

    /// Asks a variable-refresh screen for the rate that suits the stream (GAME-8).
    func show(_ pacing: FramePacing, fps: Int) { wanted = (pacing, fps); askForRate() }

    override func didMoveToWindow() { super.didMoveToWindow(); askForRate() }

    private func askForRate() {
        guard let (pacing, fps) = wanted, let screen = window?.windowScene?.screen else { return refresh.stop() }
        refresh.ask(for: pacing.refreshRate(fps: fps, highest: screen.maximumFramesPerSecond)) { CADisplayLink(target: $0, selector: $1) }
    }
}

final class VideoRenderer {
    enum Codec { case hevc, h264 }

    private let renderer: AVSampleBufferVideoRenderer
    private let codec: Codec
    private var format: CMVideoFormatDescription?
    private var parameterSets: [UInt8: [UInt8]] = [:]
    private var parameterSetsChanged = false
    private let onNeedIdr: () -> Void
    private let onFailure: () -> Void
    private let onUnsupportedPicture: () -> Void
    private var expectedHEVCSize: CMVideoDimensions?
    private var lastFrame: UInt32?
    private var waitingForKeyframe = true
    private var requestedKeyframe = false
    private var sequence: Int64 = 0

    init(layer: AVSampleBufferDisplayLayer, codec: Codec,
         onFailure: @escaping () -> Void = {}, onUnsupportedPicture: @escaping () -> Void = {},
         onNeedIdr: @escaping () -> Void) {
        renderer = layer.sampleBufferRenderer
        self.codec = codec
        self.onFailure = onFailure
        self.onUnsupportedPicture = onUnsupportedPicture
        self.onNeedIdr = onNeedIdr
    }

    // The native viewer supplies dimensions before the first media callback.
    // The legacy renderer path does not request the native HEVC policy.
    func expectHEVCPicture(width: Int, height: Int) {
        expectedHEVCSize = CMVideoDimensions(width: Int32(width), height: Int32(height))
    }

    /// Called on the media thread with one Annex-B access unit.
    func submit(_ au: UnsafeBufferPointer<UInt8>, frame: UInt32? = nil, keyframe: Bool, wait: UInt64 = 0) {
        if renderer.status == .failed || renderer.requiresFlushToResumeDecoding {
            onFailure()
            renderer.flush()
            format = nil
            waitingForKeyframe = true
        }
        if !keyframe, let lastFrame, let frame, frame != lastFrame &+ 1 { waitingForKeyframe = true }
        lastFrame = frame
        if keyframe { requestedKeyframe = false }
        let nals = Self.splitAnnexB(au)
        let needed: [UInt8] = codec == .hevc ? [32, 33, 34] : [7, 8]
        for nal in nals {
            let type = nalType(nal)
            guard needed.contains(type) else { continue }
            let bytes = Array(nal)
            if parameterSets[type] != bytes { parameterSets[type] = bytes; parameterSetsChanged = true }
        }
        // Some encoders produce separate parameter-set or metadata access units.
        guard nals.contains(where: { nal in
            let type = nalType(nal)
            return codec == .hevc ? type <= 31 : (1...5).contains(type)
        }) else { return }
        guard (keyframe || (!waitingForKeyframe && !parameterSetsChanged)), renderer.isReadyForMoreMediaData else {
            recover()
            return
        }
        if keyframe && (parameterSetsChanged || format == nil) {
            format = makeFormat(needed)
            if format == nil { onFailure() }
            parameterSetsChanged = format == nil
        }
        guard let format else { recover(); return }

        // Annex B → 4-byte big-endian length prefixes; drop parameter sets / AUD.
        var avcc = Data(capacity: au.count + nals.count * 4)
        for nal in nals where !isParameterSet(nal) {
            var len = UInt32(nal.count).bigEndian
            withUnsafeBytes(of: &len) { avcc.append(contentsOf: $0) }
            avcc.append(contentsOf: nal)
        }
        guard !avcc.isEmpty else { recover(); return }

        var block: CMBlockBuffer?
        let count = avcc.count
        guard CMBlockBufferCreateWithMemoryBlock(allocator: kCFAllocatorDefault, memoryBlock: nil, blockLength: count,
                                                 blockAllocator: kCFAllocatorDefault, customBlockSource: nil,
                                                 offsetToData: 0, dataLength: count, flags: 0,
                                                 blockBufferOut: &block) == noErr, let block,
              avcc.withUnsafeBytes({ CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block,
                                                                  offsetIntoDestination: 0, dataLength: count) }) == noErr else {
            onFailure()
            recover()
            return
        }
        var sample: CMSampleBuffer?
        var size = count
        sequence += 1
        var timing = wait > 0 ? FramePacing.timing(wait: wait)
            : CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: CMTime(value: sequence, timescale: 60), decodeTimeStamp: .invalid)
        guard CMSampleBufferCreateReady(allocator: kCFAllocatorDefault, dataBuffer: block, formatDescription: format,
                                        sampleCount: 1, sampleTimingEntryCount: 1, sampleTimingArray: &timing,
                                        sampleSizeEntryCount: 1, sampleSizeArray: &size, sampleBufferOut: &sample) == noErr,
              let sample else { onFailure(); recover(); return }
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true) as? [NSMutableDictionary],
           let a = attachments.first {
            if wait == 0 { a[kCMSampleAttachmentKey_DisplayImmediately] = true }
            if !keyframe { a[kCMSampleAttachmentKey_NotSync] = true }
        }
        renderer.enqueue(sample)
        waitingForKeyframe = false
    }

    private func recover() {
        waitingForKeyframe = true
        if !requestedKeyframe {
            requestedKeyframe = true
            onNeedIdr()
        }
    }

    /// Call only after the media thread is drained.
    func reset() {
        format = nil
        parameterSets.removeAll()
        renderer.flush(removingDisplayedImage: true, completionHandler: nil)
    }

    // MARK: - bitstream helpers

    private func nalType(_ nal: ArraySlice<UInt8>) -> UInt8 {
        guard let b = nal.first else { return 0xff }
        return codec == .hevc ? (b >> 1) & 0x3f : b & 0x1f
    }

    private func isParameterSet(_ nal: ArraySlice<UInt8>) -> Bool {
        let t = nalType(nal)
        return codec == .hevc ? (t == 32 || t == 33 || t == 34 || t == 35) : (t == 7 || t == 8 || t == 9)
    }

    private func makeFormat(_ wanted: [UInt8]) -> CMVideoFormatDescription? {
        let sets = wanted.compactMap { parameterSets[$0] }
        guard sets.count == wanted.count else { return nil }
        var fmt: CMVideoFormatDescription?
        let status: OSStatus = withPointers(sets) { ptrs, sizes in
            if codec == .hevc {
                return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    allocator: kCFAllocatorDefault, parameterSetCount: sets.count, parameterSetPointers: ptrs,
                    parameterSetSizes: sizes, nalUnitHeaderLength: 4, extensions: nil, formatDescriptionOut: &fmt)
            } else {
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: kCFAllocatorDefault, parameterSetCount: sets.count, parameterSetPointers: ptrs,
                    parameterSetSizes: sizes, nalUnitHeaderLength: 4, formatDescriptionOut: &fmt)
            }
        }
        guard status == noErr, let fmt else { return nil }
        if let expectedHEVCSize {
            let size = CMVideoFormatDescriptionGetDimensions(fmt)
            let atoms = CMFormatDescriptionGetExtension(fmt, extensionKey: kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms)
                as? [String: Data]
            guard size.width == expectedHEVCSize.width, size.height == expectedHEVCSize.height,
                  let config = atoms?["hvcC"], Self.acceptsHEVCConfiguration(config) else {
                onUnsupportedPicture()
                return nil
            }
        }
        return fmt
    }

    /// Version 1 hvcC, profile space 0/Main, 4:2:0 chroma, 8-bit luma and chroma.
    static func acceptsHEVCConfiguration(_ config: Data) -> Bool {
        let bytes = Array(config.prefix(23))
        return bytes.count == 23 && bytes[0] == 1 && bytes[1] & 0xdf == 1
            && bytes[16] & 3 == 1 && bytes[17] & 7 == 0 && bytes[18] & 7 == 0
    }

    private func withPointers<R>(_ sets: [[UInt8]], _ body: (UnsafePointer<UnsafePointer<UInt8>>, UnsafePointer<Int>) -> R) -> R {
        let bufs = sets.map { s -> UnsafeMutablePointer<UInt8> in
            let p = UnsafeMutablePointer<UInt8>.allocate(capacity: s.count)
            p.initialize(from: s, count: s.count)
            return p
        }
        defer { bufs.forEach { $0.deallocate() } }
        let ptrs = bufs.map { UnsafePointer($0) }
        let sizes = sets.map(\.count)
        return ptrs.withUnsafeBufferPointer { p in sizes.withUnsafeBufferPointer { s in body(p.baseAddress!, s.baseAddress!) } }
    }

    static func splitAnnexB(_ buf: UnsafeBufferPointer<UInt8>) -> [ArraySlice<UInt8>] {
        let a = Array(buf)
        var starts: [(Int, Int)] = [] // (start code index, payload index)
        var i = 0
        while i + 3 <= a.count {
            if a[i] == 0, a[i + 1] == 0 {
                if a[i + 2] == 1 { starts.append((i, i + 3)); i += 3; continue }
                if i + 4 <= a.count, a[i + 2] == 0, a[i + 3] == 1 { starts.append((i, i + 4)); i += 4; continue }
            }
            i += 1
        }
        var out: [ArraySlice<UInt8>] = []
        for (k, s) in starts.enumerated() {
            let end = k + 1 < starts.count ? starts[k + 1].0 : a.count
            if s.1 < end { out.append(a[s.1..<end]) }
        }
        return out
    }
}
