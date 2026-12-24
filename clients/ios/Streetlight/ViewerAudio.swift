import AVFoundation

/// Counts both pending decode work and scheduled output. An old playback
/// callback must not be allowed to release a slot in the next audio generation.
struct ViewerAudioBudget {
    static let limit = 10 // 5 ms packets, about 50 ms total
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
    /// The stream's channels: 2, 6 or 8
    private var channels = 2
    private var allowed = true
    private var alive = true
    private var mode = Mode.muted
    private var budget = ViewerAudioBudget()
    private var lastPacket: TimeInterval?
    private var lastSound: TimeInterval?

    // Only the audio queue touches the graph and session activation state.
    private var graph: SpeakerGraph?
    private var sessionActive = false
    /// The microphone is on too (GAME-10), and needs the session with or without the sound.
    private var microphone = false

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
        // Xcode 26's SDK doesn't have iOS 27's names; an app built with it keeps the older notification.
        #if compiler(>=6.4)
        if #available(iOS 27.0, *) {
            watch(AVAudioSession.didBecomeInactiveNotification) { audio, _ in audio.pause(.interrupted, deactivate: false) }
            watch(AVAudioSession.resumptionRecommendationNotification) { audio, note in
                let context = note.userInfo?[AVAudioSession.resumptionContextKey] as? AVAudioSession.ResumptionContext
                audio.finishInterruption(resume: context?.recommendation == .shouldResume)
            }
            return
        }
        #endif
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

    deinit { observers.forEach(NotificationCenter.default.removeObserver) }

    private func watch(_ name: Notification.Name, _ action: @escaping (ViewerAudio, Notification) -> Void) {
        observers.append(NotificationCenter.default.addObserver(forName: name, object: session, queue: nil) { [weak self] note in
            if let self { action(self, note) }
        })
    }

    func configure(channels: Int, sampleRate: Int) {
        lock.withLock {
            offered = SpeakerLayout.layout(channels) != nil && sampleRate == 48_000
            if offered { self.channels = channels }
        }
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
        if deactivate && sessionActive && !microphone {
            try? session.setActive(false, options: .notifyOthersOnDeactivation)
        }
        if deactivate { sessionActive = false }
    }

    private func setCategory() throws {
        if microphone { try session.setCategory(.playAndRecord, mode: .default, options: [.mixWithOthers, .defaultToSpeaker, .allowBluetoothA2DP]) }
        else { try session.setCategory(.playback, mode: .default, options: [.mixWithOthers]) }
    }

    /// Readies the audio session for the microphone, or gives that up again.
    func setMicrophone(_ on: Bool) throws {
        try queue.sync {
            guard microphone != on else { return }
            microphone = on
            do {
                try setCategory()
                if on { try session.setActive(true) }
                else if !sessionActive { try session.setActive(false, options: .notifyOthersOnDeactivation) }
            } catch {
                if on { microphone = false; try? setCategory() }
                throw error
            }
        }
    }

    private func startGraph(_ token: UInt64) {
        guard lock.withLock({ alive && budget.epoch == token && mode == .starting }) else { return }
        shutDown(deactivate: false)
        do {
            guard let graph = SpeakerGraph(channels: lock.withLock({ channels })) else { throw CoreError("Opus is unavailable.") }
            try setCategory()
            try session.setActive(true)
            sessionActive = true
            graph.routeSpeakers(session)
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
            for channel in 0..<graph.channels {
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

/// The host's sound in the stream's layout, decoded by the core (GAME-9).
private final class SpeakerGraph {
    let engine = AVAudioEngine()
    let node = AVAudioPlayerNode()
    private let decoder: SpeakerLayout.Decoder

    init?(channels: Int) {
        guard let decoder = SpeakerLayout.Decoder(channels: channels) else { return nil }
        self.decoder = decoder
        engine.attach(node)
        engine.connect(node, to: engine.mainMixerNode, format: decoder.format)
    }

    /// Once the session is active: every speaker the route has, up to the stream's.
    func routeSpeakers(_ session: AVAudioSession) {
        if decoder.channels > 2 {
            try? session.setPreferredOutputNumberOfChannels(min(decoder.channels, session.maximumOutputNumberOfChannels))
        }
        SpeakerLayout.connectOutput(of: engine)
    }

    var channels: Int { decoder.channels }

    func decode(_ bytes: Data) -> AVAudioPCMBuffer? { decoder.decode(bytes) }
}
