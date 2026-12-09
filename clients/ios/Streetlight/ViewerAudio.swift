import AVFoundation

/// Counts both pending decode work and scheduled output. An old playback
/// callback must not be allowed to release a slot in the next audio generation.
struct ViewerAudioBudget {
    static let limit = 10 // 5 ms stereo packets, about 50 ms total
    private(set) var epoch: UInt64 = 0
    private(set) var inFlight = 0

    mutating func offer() -> UInt64? {
        guard inFlight < Self.limit else { return nil }
        inFlight += 1
        return epoch
    }

    mutating func release(_ token: UInt64) {
        if token == epoch && inFlight > 0 { inFlight -= 1 }
    }

    mutating func reset() {
        epoch &+= 1
        inFlight = 0
    }
}

final class ViewerAudio: @unchecked Sendable {
    enum Status: Equatable {
        case unavailable, muted, starting, waiting, silent, playing, interrupted, routeDisconnected, failed

        var listening: Bool {
            switch self {
            case .starting, .waiting, .silent, .playing, .interrupted: true
            default: false
            }
        }
    }

    private enum Mode: Equatable { case muted, starting, running, interrupted, routeDisconnected, failed }
    private let lock = NSLock()
    private let queue = DispatchQueue(label: "dev.streetlight.ios.audio", qos: .userInitiated)
    private let session = AVAudioSession.sharedInstance()
    private var observers: [NSObjectProtocol] = []
    private var offered = false
    private var allowed = true
    private var alive = true
    private var mode = Mode.muted
    private var budget = ViewerAudioBudget()
    private var lastPacket: TimeInterval?
    private var lastSound: TimeInterval?

    // Only the audio queue touches the graph and session activation state.
    private var graph: StereoGraph?
    private var sessionActive = false

    init() {
        watch(AVAudioSession.routeChangeNotification) { audio, note in
            guard let value = note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt,
                  let reason = AVAudioSession.RouteChangeReason(rawValue: value) else { return }
            switch reason {
            case .oldDeviceUnavailable: audio.pause(.routeDisconnected)
            case .newDeviceAvailable: audio.restartIfPlaying()
            default: break
            }
        }
        watch(AVAudioSession.mediaServicesWereResetNotification) { audio, _ in audio.pause(.failed) }
        if #available(iOS 27.0, *) {
            watch(AVAudioSession.didBecomeInactiveNotification) { audio, _ in audio.pause(.interrupted, deactivate: false) }
            watch(AVAudioSession.resumptionRecommendationNotification) { audio, note in
                let context = note.userInfo?[AVAudioSession.resumptionContextKey] as? AVAudioSession.ResumptionContext
                audio.finishInterruption(resume: context?.recommendation == .shouldResume)
            }
        } else {
            watch(AVAudioSession.interruptionNotification) { audio, note in
                let type = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
                switch AVAudioSession.InterruptionType(rawValue: type ?? UInt.max) {
                case .began: audio.pause(.interrupted, deactivate: false)
                case .ended:
                    let options = note.userInfo?[AVAudioSessionInterruptionOptionKey] as? UInt ?? 0
                    audio.finishInterruption(resume: AVAudioSession.InterruptionOptions(rawValue: options).contains(.shouldResume))
                default: break
                }
            }
        }
    }

    deinit { observers.forEach(NotificationCenter.default.removeObserver) }

    private func watch(_ name: Notification.Name, _ action: @escaping (ViewerAudio, Notification) -> Void) {
        observers.append(NotificationCenter.default.addObserver(forName: name, object: session, queue: nil) { [weak self] note in
            if let self { action(self, note) }
        })
    }

    func configure(channels: Int, sampleRate: Int) {
        lock.withLock { offered = channels == 2 && sampleRate == 48_000 }
    }

    func setGrant(_ granted: Bool) {
        let epoch = lock.withLock { () -> UInt64? in
            guard allowed != granted else { return nil }
            allowed = granted
            guard !granted else { return nil }
            mode = .muted
            return nextEpoch()
        }
        if let epoch { enqueueShutdown(epoch, deactivate: true) }
    }

    var status: Status {
        lock.withLock {
            guard alive, offered, allowed else { return .unavailable }
            switch mode {
            case .muted: return .muted
            case .starting: return .starting
            case .interrupted: return .interrupted
            case .routeDisconnected: return .routeDisconnected
            case .failed: return .failed
            case .running:
                let now = ProcessInfo.processInfo.systemUptime
                guard let lastPacket, now - lastPacket < 0.8 else { return .waiting }
                if let lastSound, now - lastSound < 0.5 { return .playing }
                return .silent
            }
        }
    }

    func toggle() {
        if status.listening { pause(.muted) }
        else { begin(where: { $0 != .running && $0 != .starting }) }
    }

    func stop() {
        let epoch = lock.withLock { () -> UInt64 in
            alive = false
            mode = .muted
            return nextEpoch()
        }
        enqueueShutdown(epoch, deactivate: true)
    }

    /// Teardown runs after the media callback has joined and outside the audio queue.
    func drain() { queue.sync { shutDown(deactivate: true) } }

    func push(_ packet: UnsafeBufferPointer<UInt8>) {
        guard (1...4096).contains(packet.count) else { return }
        let token = lock.withLock { () -> UInt64? in
            guard alive, allowed, mode == .running else { return nil }
            return budget.offer()
        }
        guard let token else { return }
        let bytes = Data(packet)
        queue.async { [weak self] in self?.decode(bytes, token: token) }
    }

    private func nextEpoch() -> UInt64 {
        budget.reset()
        lastPacket = nil
        lastSound = nil
        return budget.epoch
    }

    private func finishInterruption(resume: Bool) {
        if resume { begin(where: { $0 == .interrupted }) }
        else { pause(.muted, deactivate: false, only: { $0 == .interrupted }) }
    }

    private func restartIfPlaying() { begin(where: { $0 == .running }) }

    private func begin(where shouldStart: (Mode) -> Bool) {
        let epoch = lock.withLock { () -> UInt64? in
            guard alive, offered, allowed, shouldStart(mode) else { return nil }
            mode = .starting
            return nextEpoch()
        }
        guard let epoch else { return }
        queue.async { [weak self] in self?.startGraph(epoch) }
    }

    private func pause(_ reason: Mode, deactivate: Bool = true,
                       only: (Mode) -> Bool = { $0 == .starting || $0 == .running || $0 == .interrupted }) {
        let epoch = lock.withLock { () -> UInt64? in
            guard alive, only(mode) else { return nil }
            mode = reason
            return nextEpoch()
        }
        if let epoch { enqueueShutdown(epoch, deactivate: deactivate) }
    }

    private func enqueueShutdown(_ token: UInt64, deactivate: Bool) {
        queue.async { [weak self] in
            guard let self, self.lock.withLock({ self.budget.epoch == token }) else { return }
            self.shutDown(deactivate: deactivate)
        }
    }

    private func shutDown(deactivate: Bool) {
        graph?.node.stop()
        graph?.engine.stop()
        graph = nil
        if deactivate && sessionActive {
            try? session.setActive(false, options: .notifyOthersOnDeactivation)
        }
        if deactivate { sessionActive = false }
    }

    private func startGraph(_ token: UInt64) {
        guard lock.withLock({ alive && budget.epoch == token && mode == .starting }) else { return }
        shutDown(deactivate: false)
        do {
            guard let graph = StereoGraph() else { throw CoreError("Stereo Opus is unavailable.") }
            try session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
            try session.setActive(true)
            sessionActive = true
            try graph.engine.start()
            guard lock.withLock({ alive && budget.epoch == token && mode == .starting }) else {
                graph.engine.stop()
                return
            }
            self.graph = graph
            graph.node.play()
            lock.withLock { if budget.epoch == token { mode = .running } }
        } catch {
            shutDown(deactivate: true)
            lock.withLock { if budget.epoch == token { mode = .failed } }
        }
    }

    private func decode(_ bytes: Data, token: UInt64) {
        guard lock.withLock({ alive && budget.epoch == token && mode == .running }),
              let graph, let samples = graph.decode(bytes) else {
            release(token)
            return
        }
        let now = ProcessInfo.processInfo.systemUptime
        var audible = false
        if let channels = samples.floatChannelData {
            for channel in 0..<2 {
                for sample in 0..<Int(samples.frameLength) where abs(channels[channel][sample]) >= 0.001 {
                    audible = true
                    break
                }
                if audible { break }
            }
        }
        let current = lock.withLock {
            guard alive, budget.epoch == token, mode == .running else { return false }
            lastPacket = now
            if audible { lastSound = now }
            return true
        }
        guard current else { release(token); return }
        graph.node.scheduleBuffer(samples, completionCallbackType: .dataPlayedBack) { [weak self] _ in
            self?.release(token)
        }
    }

    private func release(_ token: UInt64) { lock.withLock { budget.release(token) } }
}

private final class StereoGraph {
    let engine = AVAudioEngine()
    let node = AVAudioPlayerNode()
    private let pcm, opus: AVAudioFormat
    private let converter: AVAudioConverter

    init?() {
        var desc = AudioStreamBasicDescription(mSampleRate: 48_000, mFormatID: kAudioFormatOpus,
            mFormatFlags: 0, mBytesPerPacket: 0, mFramesPerPacket: 240, mBytesPerFrame: 0,
            mChannelsPerFrame: 2, mBitsPerChannel: 0, mReserved: 0)
        guard let pcm = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2),
              let opus = AVAudioFormat(streamDescription: &desc),
              let converter = AVAudioConverter(from: opus, to: pcm) else { return nil }
        self.pcm = pcm
        self.opus = opus
        self.converter = converter
        engine.attach(node)
        engine.connect(node, to: engine.mainMixerNode, format: pcm)
    }

    func decode(_ bytes: Data) -> AVAudioPCMBuffer? {
        guard let output = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: 960) else { return nil }
        let input = AVAudioCompressedBuffer(format: opus, packetCapacity: 1, maximumPacketSize: bytes.count)
        bytes.withUnsafeBytes { input.data.copyMemory(from: $0.baseAddress!, byteCount: bytes.count) }
        input.byteLength = UInt32(bytes.count)
        input.packetCount = 1
        input.packetDescriptions?.pointee = AudioStreamPacketDescription(mStartOffset: 0,
            mVariableFramesInPacket: 240, mDataByteSize: UInt32(bytes.count))
        var fed = false
        var error: NSError?
        converter.convert(to: output, error: &error) { _, status in
            status.pointee = fed ? .noDataNow : .haveData
            if fed { return nil }
            fed = true
            return input
        }
        return error == nil && output.frameLength > 0 ? output : nil
    }
}
