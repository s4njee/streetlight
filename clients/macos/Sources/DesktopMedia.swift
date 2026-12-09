import AVFoundation
import CoreMedia
import QuartzCore

final class DesktopMedia: @unchecked Sendable {
    let layer = AVSampleBufferDisplayLayer()

    // Configuration precedes receipt. Only the Rust media thread touches the
    // decoder state until stop has joined that thread.
    private var codec: Codec?
    private var format: CMVideoFormatDescription?
    private var needKeyframe = true
    private var lastRequest = Date.distantPast
    private let askForKeyframe: () -> Void
    private let muteOnStart: Bool
    private var player: DesktopAudio?
    private(set) var audioWarning: String?
    private let metricsLock = NSLock()
    private var submitted = 0, recoveries = 0

    init(muted: Bool, askForKeyframe: @escaping () -> Void) {
        self.muteOnStart = muted
        self.askForKeyframe = askForKeyframe
        layer.videoGravity = .resizeAspect
        layer.backgroundColor = CGColor(gray: 0, alpha: 1)
    }

    func configure(_ info: StreamInfo) -> Bool {
        guard (1...8192).contains(info.width), (1...8192).contains(info.height), info.fps > 0 else { return false }
        codec = info.codec
        if info.audio_channels == 2 && info.audio_sample_rate == 48_000 {
            player = DesktopAudio(muted: muteOnStart)
            if player == nil { audioWarning = "Mac audio output is unavailable." }
        } else {
            audioWarning = "The host did not provide stereo audio."
        }
        return true
    }

    func video(_ bytes: UnsafeBufferPointer<UInt8>, keyframe: Bool) {
        guard let codec else { return }
        let renderer = layer.sampleBufferRenderer
        if renderer.status == .failed || renderer.requiresFlushToResumeDecoding {
            renderer.flush()
            needKeyframe = true
        }
        if needKeyframe && !keyframe { requestRecovery(); return }
        guard renderer.isReadyForMoreMediaData else { needKeyframe = true; requestRecovery(); return }
        let ranges = AnnexB.units(bytes)
        if keyframe {
            if let newFormat = Self.makeFormat(bytes, ranges, codec) { format = newFormat }
        }
        guard let format else { requestRecovery(); return }
        let data = AnnexB.sample(bytes, ranges: ranges, codec: codec)
        guard !data.isEmpty, let sample = Self.makeSample(data, format, keyframe) else {
            needKeyframe = true
            requestRecovery()
            return
        }
        needKeyframe = false
        renderer.enqueue(sample)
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

    private static func makeSample(_ data: Data, _ format: CMVideoFormatDescription, _ key: Bool) -> CMSampleBuffer? {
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
        guard CMSampleBufferCreateReady(allocator: kCFAllocatorDefault, dataBuffer: block,
            formatDescription: format, sampleCount: 1, sampleTimingEntryCount: 0, sampleTimingArray: nil,
            sampleSizeEntryCount: 1, sampleSizeArray: &sized, sampleBufferOut: &sample) == noErr,
            let sample else { return nil }
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true) {
            // Use the original CF dictionary rather than bridging a copied Swift dictionary.
            let first = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(first, Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                                 Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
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

private final class DesktopAudio: @unchecked Sendable {
    private let engine = AVAudioEngine()
    private let node = AVAudioPlayerNode()
    private let pcm: AVAudioFormat
    private let opus: AVAudioFormat
    private let converter: AVAudioConverter
    private let queue = DispatchQueue(label: "dev.streetlight.audio")
    private let lock = NSLock()
    private var processed = 0
    // Include both decode jobs and submitted playback buffers in the limit (≈50 ms).
    private var inFlight = 0

    init?(muted: Bool) {
        var asbd = AudioStreamBasicDescription(mSampleRate: 48_000, mFormatID: kAudioFormatOpus,
            mFormatFlags: 0, mBytesPerPacket: 0, mFramesPerPacket: 240, mBytesPerFrame: 0,
            mChannelsPerFrame: 2, mBitsPerChannel: 0, mReserved: 0)
        guard let pcm = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2),
              let opus = AVAudioFormat(streamDescription: &asbd),
              let converter = AVAudioConverter(from: opus, to: pcm) else { return nil }
        self.pcm = pcm
        self.opus = opus
        self.converter = converter
        engine.attach(node)
        engine.connect(node, to: engine.mainMixerNode, format: pcm)
        node.volume = muted ? 0 : 1
        do { try engine.start() } catch { return nil }
        node.play()
    }

    deinit { engine.stop() }

    var decodedPackets: Int { lock.withLock { processed } }

    func setMuted(_ muted: Bool) { queue.async { [weak self] in self?.node.volume = muted ? 0 : 1 } }

    func push(_ bytes: UnsafeBufferPointer<UInt8>) {
        let accepted = lock.withLock {
            guard inFlight < 10 else { return false }
            inFlight += 1
            return true
        }
        guard accepted else { return }
        let data = Data(bytes)
        queue.async { [weak self] in self?.decode(data) }
    }

    private func releaseSlot() { lock.withLock { inFlight -= 1 } }

    private func decode(_ bytes: Data) {
        let input = AVAudioCompressedBuffer(format: opus, packetCapacity: 1, maximumPacketSize: bytes.count)
        bytes.withUnsafeBytes { input.data.copyMemory(from: $0.baseAddress!, byteCount: bytes.count) }
        input.byteLength = UInt32(bytes.count)
        input.packetCount = 1
        input.packetDescriptions?.pointee = AudioStreamPacketDescription(mStartOffset: 0,
            mVariableFramesInPacket: 240, mDataByteSize: UInt32(bytes.count))
        guard let out = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: 960) else { releaseSlot(); return }
        var fed = false
        var err: NSError?
        converter.convert(to: out, error: &err) { _, status in
            status.pointee = fed ? .noDataNow : .haveData
            if fed { return nil }
            fed = true
            return input
        }
        guard err == nil, out.frameLength > 0 else { releaseSlot(); return }
        lock.withLock { processed += 1 }
        node.scheduleBuffer(out, completionCallbackType: .dataPlayedBack) { [weak self] _ in self?.releaseSlot() }
    }
}
