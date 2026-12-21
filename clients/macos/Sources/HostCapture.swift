import AVFoundation
import CoreImage
import CoreMedia
import ScreenCaptureKit
import StreetlightHost
import VideoToolbox

final class HostCapture: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    static func canHardwareEncodeHEVC() -> Bool {
        var session: VTCompressionSession?
        let spec = [kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder as String: true] as CFDictionary
        let result = VTCompressionSessionCreate(allocator: nil, width: 1920, height: 1080,
            codecType: kCMVideoCodecType_HEVC, encoderSpecification: spec, imageBufferAttributes: nil,
            compressedDataAllocator: nil, outputCallback: nil, refcon: nil, compressionSessionOut: &session)
        if let session { VTCompressionSessionInvalidate(session) }
        return result == noErr
    }
    private weak var bridge: MacHostBridge?
    private let source: MacHostBridge.Source
    let epoch: UInt64
    private let format: HostFormat
    private let video = DispatchQueue(label: "dev.streetlight.host-video", qos: .userInteractive)
    private let audio = DispatchQueue(label: "dev.streetlight.host-audio", qos: .userInitiated)
    private let lock = NSLock()
    private var streams: [SCStream] = []
    private var timer: DispatchSourceTimer?
    private var stopped = false
    private var encoder: NativeHostEncoder? // video queue only after initialization
    private var lastImage: CVPixelBuffer? // video queue only; used for static desktops
    // Only accessed on the video queue. Buffers remain valid while the compositor reads them.
    private var tiles: [ObjectIdentifier: CGRect] = [:]
    private var images: [ObjectIdentifier: CVPixelBuffer] = [:]
    private var compositePool: CVPixelBufferPool?
    private lazy var ci = CIContext(options: [.cacheIntermediates: false])
    private var lastSubmission: UInt64 = 0
    private var frame = 0
    private var phase = 0.0

    init(bridge: MacHostBridge, source: MacHostBridge.Source, epoch: UInt64, format: HostFormat) {
        self.bridge = bridge
        self.source = source
        self.epoch = epoch
        self.format = format
    }

    func start() async throws {
        let codec = try NativeHostEncoder(format: format) { [weak self] data, key, timestamp in
            guard let self, self.active else { return }
            self.bridge?.send(data, epoch: self.epoch, keyframe: key, time: timestamp)
        }
        video.sync { if active { encoder = codec } else { codec.invalidate() } }
        guard active else { throw ViewerError("Sharing was stopped.") }
        switch source {
        case let .displays(selected):
            guard MacPermissions.canView else { throw ViewerError("Screen recording permission or an active, unlocked desktop is required.") }
            let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
            guard selected.allSatisfy({ display in
                CGDisplayBounds(display.id) == display.bounds && content.displays.contains { $0.displayID == display.id }
            }) else { throw ViewerError("An approved display is no longer available. Choose displays again on the host.") }
            let mosaic = selected.count > 1
            let canvas = selected.reduce(CGRect.null) { $0.union($1.bounds) }
            if mosaic {
                let attributes: [String: Any] = [kCVPixelBufferWidthKey as String: format.width,
                    kCVPixelBufferHeightKey as String: format.height, kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
                    kCVPixelBufferIOSurfacePropertiesKey as String: [:]]
                var pool: CVPixelBufferPool?
                guard CVPixelBufferPoolCreate(kCFAllocatorDefault, nil, attributes as CFDictionary, &pool) == noErr,
                      let pool else { throw ViewerError("Could not allocate a display canvas.") }
                video.sync { compositePool = pool }
            }
            for (index, display) in selected.enumerated() {
                guard active, !Task.isCancelled,
                      let screen = content.displays.first(where: { $0.displayID == display.id }) else {
                    throw ViewerError("Sharing was stopped.")
                }
                let rect = Self.tile(display.bounds, in: canvas, width: format.width, height: format.height)
                let config = SCStreamConfiguration()
                config.width = mosaic ? max(2, Int(rect.width.rounded()) & ~1) : format.width
                config.height = mosaic ? max(2, Int(rect.height.rounded()) & ~1) : format.height
                config.pixelFormat = mosaic ? kCVPixelFormatType_32BGRA : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
                if !mosaic { config.colorMatrix = kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2 }
                config.colorSpaceName = CGColorSpace.itur_709
                config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(format.fps))
                config.queueDepth = 3
                config.showsCursor = true
                config.capturesAudio = format.audio && index == 0
                config.sampleRate = 48_000
                config.channelCount = 2
                config.excludesCurrentProcessAudio = true
                let s = SCStream(filter: SCContentFilter(display: screen, excludingWindows: []), configuration: config, delegate: self)
                try s.addStreamOutput(self, type: .screen, sampleHandlerQueue: video)
                if config.capturesAudio { try s.addStreamOutput(self, type: .audio, sampleHandlerQueue: audio) }
                if mosaic { video.sync { tiles[ObjectIdentifier(s)] = rect } }
                let assigned = lock.withLock { if stopped { return false }; streams.append(s); return true }
                guard assigned else { throw ViewerError("Sharing was stopped.") }
                try await s.startCapture()
                if !active || Task.isCancelled { try? await s.stopCapture(); throw ViewerError("Sharing was stopped.") }
            }
            if mosaic {
                startTimer(every: .nanoseconds(1_000_000_000 / format.fps)) { [weak self] in self?.compose() }
            } else {
                startTimer(every: .milliseconds(300)) { [weak self] in self?.refreshIdleDisplay() }
            }
        case .synthetic:
            startTimer(every: .nanoseconds(1_000_000_000 / format.fps)) { [weak self] in self?.syntheticFrame() }
        #if STREETLIGHT_VIEWER_CHECKS
        case let .labWindow(windowID):
            let window = try await Self.findLabWindow(windowID)
            let filter = SCContentFilter(desktopIndependentWindow: window)
            let config = SCStreamConfiguration()
            config.width = format.width
            config.height = format.height
            config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
            config.colorMatrix = kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2
            config.colorSpaceName = CGColorSpace.itur_709
            config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(format.fps))
            config.queueDepth = 3
            config.showsCursor = false
            config.capturesAudio = false
            let stream = SCStream(filter: filter, configuration: config, delegate: self)
            try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: video)
            let assigned = lock.withLock { if stopped { return false }; streams.append(stream); return true }
            guard assigned else { throw ViewerError("Sharing was stopped.") }
            try await stream.startCapture()
            if !active || Task.isCancelled { try? await stream.stopCapture(); throw ViewerError("Sharing was stopped.") }
        #endif
        }
    }

    #if STREETLIGHT_VIEWER_CHECKS
    static func findLabWindow(_ windowID: CGWindowID) async throws -> SCWindow {
        guard MacPermissions.canView else { throw ViewerError("Allow screen recording for the capture lab on the Mac.") }
        let owned = ProcessInfo.processInfo.processIdentifier
        // Window capture is independent of its current occlusion or Space.
        // Never substitute a different window or a display if this one disappears.
        for attempt in 0..<8 {
            let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: false)
            if let window = content.windows.first(where: {
                $0.windowID == windowID && $0.owningApplication?.processID == owned
            }) {
                return window
            }
            if attempt < 7 { try await Task.sleep(for: .milliseconds(250)) }
        }
        throw ViewerError("The isolated Streetlight test window is no longer available.")
    }
    #endif

    private func startTimer(every: DispatchTimeInterval, handler: @escaping @Sendable () -> Void) {
        let t = DispatchSource.makeTimerSource(queue: video)
        t.schedule(deadline: .now() + every, repeating: every)
        t.setEventHandler(handler: handler)
        lock.withLock {
            if stopped { t.cancel(); t.resume() }
            else { timer = t; t.resume() }
        }
    }

    var active: Bool { lock.withLock { !stopped } }

    func stop() {
        let old = lock.withLock { () -> [SCStream] in
            stopped = true
            timer?.cancel()
            timer = nil
            defer { streams.removeAll() }
            return streams
        }
        video.sync {
            lastImage = nil; images.removeAll(); tiles.removeAll(); compositePool = nil
            encoder?.invalidate(); encoder = nil
        }
        for s in old { Task.detached { try? await s.stopCapture() } }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        if active { bridge?.report(error.localizedDescription, for: epoch) }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard active, sample.isValid else { return }
        guard MacPermissions.canView else {
            bridge?.report("Sharing stopped because the screen locked or capture access changed.", for: epoch)
            return
        }
        switch type {
        case .screen:
            guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
                  let raw = attachments.first?[.status] as? Int, let status = SCFrameStatus(rawValue: raw) else { return }
            if status == .blank || status == .suspended || status == .stopped {
                bridge?.report("The selected display is no longer available. Start sharing again when it is active.", for: epoch)
                return
            }
            guard status == .complete, let image = sample.imageBuffer else { return }
            if tiles[ObjectIdentifier(stream)] != nil {
                images[ObjectIdentifier(stream)] = image
            } else {
                lastImage = image
                encode(image, pts: CMClockGetTime(CMClockGetHostTimeClock()))
            }
        case .audio:
            if let pcm = Self.floatStereo(sample) { bridge?.send(pcm, epoch: epoch) }
        default: break
        }
    }

    static func tile(_ rect: CGRect, in canvas: CGRect, width: Int, height: Int) -> CGRect {
        let sx = CGFloat(width) / canvas.width, sy = CGFloat(height) / canvas.height
        // CoreImage is bottom-up; CGDisplayBounds and Streetlight input are top-down.
        return CGRect(x: (rect.minX - canvas.minX) * sx, y: (canvas.maxY - rect.maxY) * sy,
                      width: rect.width * sx, height: rect.height * sy)
    }

    private func compose() {
        guard active, MacPermissions.canView, let compositePool, images.count == tiles.count else { return }
        var pixel: CVPixelBuffer?
        let attrs = [kCVPixelBufferPoolAllocationThresholdKey as String: 6] as CFDictionary
        guard CVPixelBufferPoolCreatePixelBufferWithAuxAttributes(kCFAllocatorDefault, compositePool, attrs, &pixel) == noErr,
              let pixel, let colorSpace = CGColorSpace(name: CGColorSpace.itur_709) else { return }
        let extent = CGRect(x: 0, y: 0, width: format.width, height: format.height)
        var canvas = CIImage(color: .black).cropped(to: extent)
        for (id, rect) in tiles {
            guard let buffer = images[id] else { return }
            let image = CIImage(cvPixelBuffer: buffer)
            let placed = image.transformed(by: CGAffineTransform(scaleX: rect.width / image.extent.width,
                y: rect.height / image.extent.height)).transformed(by: CGAffineTransform(translationX: rect.minX, y: rect.minY))
            canvas = placed.composited(over: canvas)
        }
        ci.render(canvas, to: pixel, bounds: extent, colorSpace: colorSpace)
        encode(pixel, pts: CMClockGetTime(CMClockGetHostTimeClock()))
    }

    private func encode(_ image: CVPixelBuffer, pts: CMTime) {
        guard let bridge, let controls = bridge.controls(epoch), let encoder else { return }
        lastSubmission = DispatchTime.now().uptimeNanoseconds
        if !encoder.encode(image, pts: pts, capture: sl_host_now_us(), kbps: controls.bitrate, force: controls.force) {
            bridge.forceKeyframe(epoch)
        }
    }

    private func refreshIdleDisplay() {
        guard active, MacPermissions.canView, let lastImage,
              DispatchTime.now().uptimeNanoseconds - lastSubmission >= 250_000_000 else { return }
        // ScreenCaptureKit may only send idle statuses on a static desktop. Retain
        // a single pixel buffer so a new media peer or an IDR request still gets a picture.
        encode(lastImage, pts: CMClockGetTime(CMClockGetHostTimeClock()))
    }

    // Exercise the same VideoToolbox and Opus paths without a screen permission or real desktop pixels.
    private func syntheticFrame() {
        guard active else { return }
        #if STREETLIGHT_VIEWER_CHECKS
        if format.fps > 30 && ProcessInfo.processInfo.environment["STREETLIGHT_FIXTURE_BLOCK_HIGH_MOTION"] == "1" {
            return
        }
        #endif
        var pixel: CVPixelBuffer?
        let attrs = [kCVPixelBufferIOSurfacePropertiesKey as String: [:]] as CFDictionary
        guard CVPixelBufferCreate(kCFAllocatorDefault, format.width, format.height, kCVPixelFormatType_32BGRA, attrs, &pixel) == noErr,
              let pixel else { return }
        CVPixelBufferLockBaseAddress(pixel, [])
        if let base = CVPixelBufferGetBaseAddress(pixel) {
            let stride = CVPixelBufferGetBytesPerRow(pixel)
            memset(base, 28, stride * format.height)
            let width = min(130, format.width / 3)
            let x = (frame * 9) % (format.width - width)
            for y in (format.height / 4)..<(format.height * 3 / 4) { memset(base.advanced(by: y * stride + x * 4), 220, width * 4) }
        }
        CVPixelBufferUnlockBaseAddress(pixel, [])
        encode(pixel, pts: CMTime(value: CMTimeValue(frame), timescale: CMTimeScale(format.fps)))
        frame += 1
        if format.audio {
            var pcm: [Float] = []
            for _ in 0..<(48_000 / format.fps) {
                let v = Float(sin(phase) * 0.04)
                phase += 2 * Double.pi * 440 / 48_000
                pcm.append(v); pcm.append(v)
            }
            bridge?.send(pcm, epoch: epoch)
        }
    }

    private static func floatStereo(_ sample: CMSampleBuffer) -> [Float]? {
        guard let format = sample.formatDescription, let desc = CMAudioFormatDescriptionGetStreamBasicDescription(format)?.pointee,
              desc.mSampleRate == 48_000, desc.mChannelsPerFrame == 2, desc.mBitsPerChannel == 32,
              desc.mFormatID == kAudioFormatLinearPCM, desc.mFormatFlags & kAudioFormatFlagIsFloat != 0 else { return nil }
        let count = sample.numSamples
        guard (1...8192).contains(count) else { return nil }
        let size = MemoryLayout<AudioBufferList>.size + MemoryLayout<AudioBuffer>.stride
        let raw = UnsafeMutableRawPointer.allocate(byteCount: size, alignment: 16)
        defer { raw.deallocate() }
        let abl = raw.bindMemory(to: AudioBufferList.self, capacity: 1)
        var block: CMBlockBuffer?
        guard CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(sample, bufferListSizeNeededOut: nil,
            bufferListOut: abl, bufferListSize: size, blockBufferAllocator: kCFAllocatorDefault,
            blockBufferMemoryAllocator: kCFAllocatorDefault, flags: UInt32(kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment),
            blockBufferOut: &block) == noErr else { return nil }
        return withExtendedLifetime(block) {
            let buffers = UnsafeMutableAudioBufferListPointer(abl)
            if buffers.count == 1, buffers[0].mDataByteSize >= count * 8, let stereo = buffers[0].mData {
                return Array(UnsafeBufferPointer(start: stereo.assumingMemoryBound(to: Float.self), count: count * 2))
            }
            if buffers.count == 2, buffers[0].mDataByteSize >= count * 4, buffers[1].mDataByteSize >= count * 4,
               let a = buffers[0].mData, let b = buffers[1].mData {
                let left = a.assumingMemoryBound(to: Float.self), right = b.assumingMemoryBound(to: Float.self)
                var pcm = [Float](repeating: 0, count: count * 2)
                for index in 0..<count { pcm[index * 2] = left[index]; pcm[index * 2 + 1] = right[index] }
                return pcm
            }
            return nil
        }
    }
}

private final class NativeHostEncoder: @unchecked Sendable {
    private var session: VTCompressionSession?
    private let codec: Codec
    private var rate: UInt32 = 0
    private let output: (Data, Bool, UInt32) -> Void

    init(format: HostFormat, output: @escaping (Data, Bool, UInt32) -> Void) throws {
        self.output = output
        guard format.codec != .sharp else { throw ViewerError("This Mac does not encode H.264 4:4:4.") }
        codec = format.codec
        var vt: VTCompressionSession?
        let spec = [kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder as String: true] as CFDictionary
        let status = VTCompressionSessionCreate(allocator: kCFAllocatorDefault, width: Int32(format.width), height: Int32(format.height),
            codecType: format.codec == .h264 ? kCMVideoCodecType_H264 : kCMVideoCodecType_HEVC,
            encoderSpecification: spec, imageBufferAttributes: nil, compressedDataAllocator: nil,
            outputCallback: hostCompressedFrame, refcon: Unmanaged.passUnretained(self).toOpaque(), compressionSessionOut: &vt)
        guard status == noErr, let vt else { throw ViewerError("VideoToolbox encoder unavailable (\(status)).") }
        session = vt
        let props: [String: Any] = [kVTCompressionPropertyKey_RealTime as String: true,
            kVTCompressionPropertyKey_AllowFrameReordering as String: false,
            kVTCompressionPropertyKey_AllowOpenGOP as String: false,
            kVTCompressionPropertyKey_ExpectedFrameRate as String: format.fps,
            kVTCompressionPropertyKey_MaxKeyFrameInterval as String: format.fps,
            kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration as String: 1.0,
            kVTCompressionPropertyKey_MaxFrameDelayCount as String: 2,
            kVTCompressionPropertyKey_YCbCrMatrix as String: kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2,
            kVTCompressionPropertyKey_ColorPrimaries as String: kCMFormatDescriptionColorPrimaries_ITU_R_709_2,
            kVTCompressionPropertyKey_TransferFunction as String: kCMFormatDescriptionTransferFunction_ITU_R_709_2]
        for (key, value) in props { _ = VTSessionSetProperty(vt, key: key as CFString, value: value as CFTypeRef) }
        let profile = format.codec == .h264 ? kVTProfileLevel_H264_Main_AutoLevel : kVTProfileLevel_HEVC_Main_AutoLevel
        _ = VTSessionSetProperty(vt, key: kVTCompressionPropertyKey_ProfileLevel, value: profile)
        let ready = VTCompressionSessionPrepareToEncodeFrames(vt)
        guard ready == noErr else { invalidate(); throw ViewerError("VideoToolbox could not prepare to encode (\(ready)).") }
    }

    func invalidate() {
        if let session { VTCompressionSessionInvalidate(session); self.session = nil }
    }

    deinit { invalidate() }

    func encode(_ image: CVPixelBuffer, pts: CMTime, capture: UInt32, kbps: UInt32, force: Bool) -> Bool {
        guard let session else { return false }
        let changed = rate != kbps
        if changed { _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: NSNumber(value: kbps * 1000)); rate = kbps }
        let options = force || changed ? [kVTEncodeFrameOptionKey_ForceKeyFrame as String: true] as CFDictionary : nil
        var flags = VTEncodeInfoFlags()
        let result = VTCompressionSessionEncodeFrame(session, imageBuffer: image, presentationTimeStamp: pts,
            duration: .invalid, frameProperties: options, sourceFrameRefcon: UnsafeMutableRawPointer(bitPattern: UInt(capture) + 1), infoFlagsOut: &flags)
        return result == noErr && !flags.contains(.frameDropped)
    }

    fileprivate func submit(_ sample: CMSampleBuffer, time: UInt32) {
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[String: Any]]
        let key = attachments?.first?[kCMSampleAttachmentKey_NotSync as String] as? Bool != true
        guard let format = sample.formatDescription, let block = sample.dataBuffer, block.dataLength > 0 else { return }
        var data = Data()
        var count = 0
        var nalLength: Int32 = 0
        func params(_ i: Int, _ pointer: UnsafeMutablePointer<UnsafePointer<UInt8>?>?, _ size: UnsafeMutablePointer<Int>?) -> OSStatus {
            if codec == .h264 { return CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, parameterSetIndex: i,
                parameterSetPointerOut: pointer, parameterSetSizeOut: size, parameterSetCountOut: &count, nalUnitHeaderLengthOut: &nalLength) }
            return CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(format, parameterSetIndex: i,
                parameterSetPointerOut: pointer, parameterSetSizeOut: size, parameterSetCountOut: &count, nalUnitHeaderLengthOut: &nalLength)
        }
        guard params(0, nil, nil) == noErr, (1...4).contains(nalLength) else { return }
        let prefix: [UInt8] = [0, 0, 0, 1]
        if key {
            for i in 0..<count {
                var ptr: UnsafePointer<UInt8>?, size = 0
                if params(i, &ptr, &size) == noErr, let ptr {
                    data.append(contentsOf: prefix)
                    data.append(ptr, count: size)
                }
            }
        }
        var packet = Data(count: block.dataLength)
        guard packet.withUnsafeMutableBytes({ CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: $0.count, destination: $0.baseAddress!) }) == noErr else { return }
        var offset = 0
        while offset + Int(nalLength) <= packet.count {
            let size = packet[offset..<offset + Int(nalLength)].reduce(0) { ($0 << 8) | Int($1) }
            offset += Int(nalLength)
            guard size > 0, size <= packet.count - offset else { return }
            data.append(contentsOf: prefix)
            data.append(packet[offset..<offset + size])
            offset += size
        }
        if offset == packet.count && !data.isEmpty { output(data, key, time) }
    }
}

private let hostCompressedFrame: VTCompressionOutputCallback = { ctx, timestamp, status, _, sample in
    guard let ctx, let timestamp, status == noErr, let sample else { return }
    Unmanaged<NativeHostEncoder>.fromOpaque(ctx).takeUnretainedValue().submit(sample, time: UInt32(truncatingIfNeeded: UInt(bitPattern: timestamp) - 1))
}
