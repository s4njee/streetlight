import AVFoundation
import CoreMedia
import QuartzCore
import StreetlightCore

final class DesktopMedia: @unchecked Sendable {
    let layer = AVSampleBufferDisplayLayer()

    /// A layer the frames go to, and whether it waits for a keyframe to start decoding again
    private final class Output {
        let layer: AVSampleBufferDisplayLayer
        var needKeyframe = true
        init(_ layer: AVSampleBufferDisplayLayer) { self.layer = layer }
    }

    // Configuration precedes receipt. Only the Rust media thread touches the
    // decoder state until stop has joined that thread.
    private var codec: Codec?
    private var format: CMVideoFormatDescription?
    /// `layer`, then one for each other screen's window (DESK-7)
    private var outputs: [Output]
    private let outputsLock = NSLock()
    private var lastRequest = Date.distantPast
    private let askForKeyframe: () -> Void
    private let muteOnStart: Bool
    private var player: DesktopAudio?
    /// The channels the sound was set up for, so a resize leaves it playing as it was.
    private var channels: Int?
    private(set) var audioWarning: String?
    private let metricsLock = NSLock()
    private var submitted = 0, recoveries = 0

    init(muted: Bool, askForKeyframe: @escaping () -> Void) {
        self.muteOnStart = muted
        self.askForKeyframe = askForKeyframe
        outputs = [Output(layer)]
        layer.videoGravity = .resizeAspect
        layer.backgroundColor = CGColor(gray: 0, alpha: 1)
    }

    /// Another layer that shows every frame, for a window on another screen (DESK-7). It starts
    /// at the next keyframe, which it asks for.
    func addOutput() -> AVSampleBufferDisplayLayer {
        let added = AVSampleBufferDisplayLayer()
        added.videoGravity = .resize
        added.backgroundColor = CGColor(gray: 0, alpha: 1)
        outputsLock.withLock { outputs.append(Output(added)) }
        askForKeyframe()
        return added
    }

    /// Stops feeding the other screens' layers.
    func removeOutputs() { outputsLock.withLock { outputs.removeSubrange(1...) } }

    func configure(_ info: StreamInfo) -> Bool {
        guard (1...8192).contains(info.width), (1...8192).contains(info.height), info.fps > 0 else { return false }
        codec = info.codec
        // Again when the host's monitor follows this window to a new size: same sound, same mute.
        if channels == info.audio_channels { return true }
        channels = info.audio_channels
        if SpeakerLayout.layout(info.audio_channels) != nil && info.audio_sample_rate == 48_000 {
            player = DesktopAudio(channels: info.audio_channels, muted: muteOnStart)
            if player == nil { audioWarning = "Mac audio output is unavailable." }
        } else {
            audioWarning = info.audio_channels == 0 ? "The host did not provide audio."
                : "The host's \(info.audio_channels)-channel audio can't play on this Mac."
        }
        return true
    }

    func video(_ bytes: UnsafeBufferPointer<UInt8>, keyframe: Bool, wait: UInt64 = 0) {
        guard let codec else { return }
        // Each layer decodes the frame for itself.
        let ready = outputsLock.withLock { outputs }.filter { output in
            let renderer = output.layer.sampleBufferRenderer
            if renderer.status == .failed || renderer.requiresFlushToResumeDecoding {
                renderer.flush()
                output.needKeyframe = true
            }
            if output.needKeyframe && !keyframe { requestRecovery(); return false }
            guard renderer.isReadyForMoreMediaData else { output.needKeyframe = true; requestRecovery(); return false }
            return true
        }
        guard !ready.isEmpty else { return }
        let ranges = AnnexB.units(bytes)
        if keyframe {
            if let newFormat = Self.makeFormat(bytes, ranges, codec) { format = newFormat }
        }
        guard let format else { requestRecovery(); return }
        let data = AnnexB.sample(bytes, ranges: ranges, codec: codec)
        guard !data.isEmpty, let sample = Self.makeSample(data, format, keyframe, wait: wait) else {
            for output in ready { output.needKeyframe = true }
            requestRecovery()
            return
        }
        for output in ready {
            output.needKeyframe = false
            output.layer.sampleBufferRenderer.enqueue(sample)
        }
        metricsLock.withLock { submitted += 1 }
    }

    private func requestRecovery() {
        let now = Date()
        if now.timeIntervalSince(lastRequest) >= 0.3 {
            lastRequest = now
            metricsLock.withLock { recoveries += 1 }
            askForKeyframe()
        }
    }

    func audio(_ bytes: UnsafeBufferPointer<UInt8>) { player?.push(bytes) }
    func setMuted(_ muted: Bool) { player?.setMuted(muted) }
    var counts: (video: Int, audio: Int, recovery: Int) {
        let video = metricsLock.withLock { (submitted, recoveries) }
        return (video.0, player?.decodedPackets ?? 0, video.1)
    }

    private static func makeSample(_ data: Data, _ format: CMVideoFormatDescription, _ key: Bool, wait: UInt64) -> CMSampleBuffer? {
        var block: CMBlockBuffer?
        let size = data.count
        guard CMBlockBufferCreateWithMemoryBlock(allocator: kCFAllocatorDefault, memoryBlock: nil,
            blockLength: size, blockAllocator: kCFAllocatorDefault, customBlockSource: nil,
            offsetToData: 0, dataLength: size, flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &block) == noErr, let block else { return nil }
        let copied = data.withUnsafeBytes { CMBlockBufferReplaceDataBytes(with: $0.baseAddress!,
            blockBuffer: block, offsetIntoDestination: 0, dataLength: size) }
        guard copied == noErr else { return nil }
        var sized = size
        var sample: CMSampleBuffer?
        let timings = wait > 0 ? [FramePacing.timing(wait: wait)] : []
        guard CMSampleBufferCreateReady(allocator: kCFAllocatorDefault, dataBuffer: block,
            formatDescription: format, sampleCount: 1, sampleTimingEntryCount: timings.count, sampleTimingArray: timings,
            sampleSizeEntryCount: 1, sampleSizeArray: &sized, sampleBufferOut: &sample) == noErr,
            let sample else { return nil }
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true) {
            // Use the original CF dictionary rather than bridging a copied Swift dictionary.
            let first = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            if wait == 0 {
                CFDictionarySetValue(first, Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                                     Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
            }
            if !key {
                CFDictionarySetValue(first, Unmanaged.passUnretained(kCMSampleAttachmentKey_NotSync).toOpaque(),
                                     Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
            }
        }
        return sample
    }

    private static func makeFormat(_ bytes: UnsafeBufferPointer<UInt8>, _ ranges: [Range<Int>],
                                   _ codec: Codec) -> CMVideoFormatDescription? {
        var pointers: [UnsafePointer<UInt8>] = [], sizes: [Int] = []
        guard let base = bytes.baseAddress else { return nil }
        for type in AnnexB.parameterTypes(codec) {
            guard let nal = ranges.first(where: { AnnexB.type(bytes[$0.lowerBound], codec: codec) == type }) else { return nil }
            pointers.append(base.advanced(by: nal.lowerBound))
            sizes.append(nal.count)
        }
        var format: CMVideoFormatDescription?
        let status = pointers.withUnsafeBufferPointer { pointers in
            sizes.withUnsafeBufferPointer { sizes in
                if codec == .hevc {
                    return CMVideoFormatDescriptionCreateFromHEVCParameterSets(allocator: kCFAllocatorDefault,
                        parameterSetCount: pointers.count, parameterSetPointers: pointers.baseAddress!,
                        parameterSetSizes: sizes.baseAddress!, nalUnitHeaderLength: 4, extensions: nil,
                        formatDescriptionOut: &format)
                }
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator: kCFAllocatorDefault,
                    parameterSetCount: pointers.count, parameterSetPointers: pointers.baseAddress!,
                    parameterSetSizes: sizes.baseAddress!, nalUnitHeaderLength: 4, formatDescriptionOut: &format)
            }
        }
        return status == noErr ? format : nil
    }
}

/// How much sound waits before it plays, in 5 ms packets, so that packets arriving unevenly leave no
/// gaps. It grows when the sound ran dry and shrinks again after a while without that.
struct AudioCushion {
    enum Step: Equatable { case hold, play, drop }
    static let smallest = 6, largest = 16
    private(set) var target = smallest
    private var held = 0, queued = 0
    private var waiting = true
    private var ranDry = -Double.infinity, arrived = -Double.infinity, settled = -Double.infinity

    /// Whether packets held so far belong to a sound that ended.
    func stale(at now: Double) -> Bool { waiting && held > 0 && now - arrived > 0.3 }

    /// A packet came: `play` is it and all held ones.
    mutating func packet(at now: Double, quiet: Bool) -> Step {
        if stale(at: now) { held = 0 }
        arrived = now
        if waiting {
            // A PC that plays nothing sends nothing; only a short gap is the network's.
            if held == 0, now - ranDry < 0.3 { (target, settled) = (min(Self.largest, target + 2), now) }
            held += 1
            guard held >= target else { return .hold }
            (queued, held, waiting) = (held, 0, false)
            return .play
        }
        if target > Self.smallest, now - settled > 30 { (target, settled) = (target - 1, now) }
        // Late sound is cut where nobody hears it, or when there is far too much.
        if queued >= target + 12 || (quiet && queued > target + 4) { return .drop }
        queued += 1
        return .play
    }

    mutating func played(at now: Double) {
        queued = max(0, queued - 1)
        if queued == 0 { (waiting, ranDry) = (true, now) }
    }
}

/// The host's sound, decoded by the core and played in the stream's layout; macOS mixes it to
/// the Mac's speakers.
private final class DesktopAudio: @unchecked Sendable {
    private let engine = AVAudioEngine()
    private let node = AVAudioPlayerNode()
    private let decoder: SpeakerLayout.Decoder
    private let queue = DispatchQueue(label: "dev.streetlight.audio")
    private let lock = NSLock()
    private var processed = 0
    // Packets waiting for the decoder; more than this means it is stuck.
    private var waiting = 0
    // On `queue`
    private var cushion = AudioCushion()
    private var held: [AVAudioPCMBuffer] = []

    init?(channels: Int, muted: Bool) {
        guard let decoder = SpeakerLayout.Decoder(channels: channels) else { return nil }
        self.decoder = decoder
        engine.attach(node)
        engine.connect(node, to: engine.mainMixerNode, format: decoder.format)
        SpeakerLayout.connectOutput(of: engine)
        node.volume = muted ? 0 : 1
        do { try engine.start() } catch { return nil }
        node.play()
    }

    deinit { engine.stop() }

    var decodedPackets: Int { lock.withLock { processed } }

    func setMuted(_ muted: Bool) { queue.async { [weak self] in self?.node.volume = muted ? 0 : 1 } }

    func push(_ bytes: UnsafeBufferPointer<UInt8>) {
        let accepted = lock.withLock {
            guard waiting < 64 else { return false }
            waiting += 1
            return true
        }
        guard accepted else { return }
        let data = Data(bytes)
        queue.async { [weak self] in self?.decode(data) }
    }

    private static var now: Double { ProcessInfo.processInfo.systemUptime }

    private func decode(_ bytes: Data) {
        // Dropped packets are decoded too, or the next one would click.
        let decoded = decoder.decode(bytes)
        lock.withLock { waiting -= 1; if decoded != nil { processed += 1 } }
        guard let out = decoded else { return }
        let now = Self.now
        if cushion.stale(at: now) { held.removeAll() }
        switch cushion.packet(at: now, quiet: Self.isQuiet(out)) {
        case .drop: return
        case .hold: held.append(out)
        case .play:
            if let first = held.first { Self.fadeIn(first) }
            for buffer in held + [out] {
                node.scheduleBuffer(buffer, completionCallbackType: .dataRendered) { [weak self] _ in
                    self?.queue.async { self?.cushion.played(at: Self.now) }
                }
            }
            held.removeAll()
        }
    }

    private static func isQuiet(_ buffer: AVAudioPCMBuffer) -> Bool {
        guard let planes = buffer.floatChannelData else { return true }
        return (0..<Int(buffer.format.channelCount)).allSatisfy { channel in
            (0..<Int(buffer.frameLength)).allSatisfy { abs(planes[channel][$0]) < 0.003 }
        }
    }

    private static func fadeIn(_ buffer: AVAudioPCMBuffer) {
        guard let planes = buffer.floatChannelData else { return }
        let frames = Int(buffer.frameLength)
        for channel in 0..<Int(buffer.format.channelCount) {
            for frame in 0..<frames { planes[channel][frame] *= Float(frame) / Float(frames) }
        }
    }
}
