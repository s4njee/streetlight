import Foundation
import OSLog
import SwiftUI
import VideoToolbox

/// Cross-thread cancellation slot. A connect that returns after cancellation
/// cannot install its handle or update the current generation.
final class ViewerAttempt: @unchecked Sendable {
    let route: String
    let expected: String?
    private let lock = NSLock()
    private var cancelled = false
    private var connection: (any ViewerPeer)?

    init(route: String, expected: String?) { self.route = route; self.expected = expected }
    var peer: (any ViewerPeer)? { lock.withLock { connection } }
    var isCancelled: Bool { lock.withLock { cancelled } }

    func install(_ peer: any ViewerPeer) -> Bool {
        let installed = lock.withLock {
            guard !cancelled else { return false }
            connection = peer
            return true
        }
        if !installed { peer.cancel() }
        return installed
    }

    func invalidate(interrupt: Bool) {
        let peer = lock.withLock {
            cancelled = true
            return connection
        }
        if interrupt { peer?.cancel() }
    }

    /// Runs on the serial worker after in-flight connect, pair or start returns.
    func drain() {
        let peer = lock.withLock {
            let peer = connection
            connection = nil
            return peer
        }
        peer?.stop()
        peer?.cancel()
    }
}

private final class ClipboardFlight: @unchecked Sendable {
    private let lock = NSLock()
    private var active = true
    var isActive: Bool { lock.withLock { active } }
    func cancel() { lock.withLock { active = false } }
}

@MainActor
final class ViewerModel: ObservableObject {
    /// `busy`: another viewer has the desktop, and this device may ask to watch; `asking`: it
    /// asked (DESK-6)
    enum Phase: Equatable { case hosts, connecting, pairing, starting, busy, asking, viewing, reconnecting }

    private struct Recovery {
        let id = UUID()
        let fingerprint: String
        let routes: [String]
        /// The app on screen when the connection dropped: resumed only if the host kept it.
        var app: String?
        var attempts = 0
    }

    @Published var address = ""
    @Published private(set) var phase: Phase = .hosts
    @Published private(set) var saved: [SavedViewerHost] = []
    @Published private(set) var issue: String?
    /// What came of waking a saved desktop (REACH-1), or of testing the network to it (REACH-4)
    @Published private(set) var hostNote: String?
    @Published private(set) var host = ""
    @Published private(set) var pin = ""
    @Published private(set) var media: ViewerMedia?
    @Published private(set) var format: ViewerFormat?
    @Published private(set) var grant: ViewerGrant?
    @Published private(set) var network: ViewerNetworkStats?
    @Published private(set) var firstFrameMS: Int?
    @Published private(set) var presented: Int?
    @Published private(set) var decodeErrors = 0
    @Published private(set) var audioStatus = ViewerAudio.Status.unavailable
    @Published private(set) var displayList: RemoteDisplayList?
    @Published private(set) var displayTarget: RemoteDisplayTarget?
    /// The host's apps, when this device may start them, and the one on screen (nil: the desktop).
    @Published private(set) var apps: [RemoteApp] = []
    @Published private(set) var runningApp: String?
    /// The game the host keeps running (GAME-2), as last asked.
    @Published private(set) var hostGame: RemoteAppSession?
    /// Pictures for `apps`, from the host.
    @Published private(set) var artwork: [String: Image] = [:]
    @Published private(set) var pictureNotice: String?
    @Published private(set) var codecNotice: String?
    @Published private(set) var codec = ViewerCodec.h264
    @Published private(set) var pictureMode = ViewerPictureMode.standard
    @Published private(set) var motionNotice: String?
    /// While the PC is locked: that the picture is paused, or that its password may be typed
    @Published private(set) var lockMessage: String?
    @Published private(set) var quality = ViewerQuality.balanced
    /// A controller drawn over the picture (GAME-6), while this device controls or plays along
    @Published var touchControls = UserDefaults.standard.bool(forKey: "touchControls") {
        didSet {
            UserDefaults.standard.set(touchControls, forKey: "touchControls")
            if touchControls { loadTouchLayout() } else { gamepads.leaveScreen() }
        }
    }
    @Published var touchLayout = TouchLayout()
    @Published private(set) var touchEditing = false
    @Published private(set) var touchProblem: String?
    /// How frames that arrive unevenly show (GAME-8)
    @Published var pacing = FramePacing.kept {
        didSet { FramePacing.kept = pacing; current?.peer?.setPacing(pacing); media?.view.show(pacing, fps: pictureMode.fps) }
    }
    @Published private(set) var controlArmed = false
    /// This device watches, and its controllers play (GAME-13)
    @Published private(set) var playsAlong = false
    @Published private(set) var heldKeys = Set<UInt16>()
    /// The on-screen keyboard shows (DESK-11).
    @Published private(set) var typing = false
    /// The pencil erases (DESK-12).
    @Published var erasing = false
    @Published private(set) var inputMode = ViewerInputMode.trackpad
    @Published private(set) var clipboardMessage: String?
    @Published private(set) var clipboardBusy = false
    /// The stream being saved on this device, and what the last recording saved (DESK-15)
    @Published private(set) var recording: RecordingStatus?
    @Published private(set) var recordingNote: String?
    private var recordingTimer: Timer?
    /// This device's microphone is on for the PC (GAME-10)
    @Published private(set) var microphoneOn = false
    @Published private(set) var microphoneBusy = false
    private var microphone: MicrophoneCapture?
    private var microphoneTimer: Timer?
    /// Who else is in the stream, and who asks (DESK-6)
    @Published private(set) var room: ViewerRoom?
    @Published private(set) var roomMessage: String?
    var clipboardReadable: Bool { phase == .viewing && hasClipboard && ViewerClipboardAction.read.allowed(grant) }
    var clipboardWritable: Bool { phase == .viewing && hasClipboard && ViewerClipboardAction.write("").allowed(grant) }
    var chatAvailable: Bool { phase == .viewing && hasChat && grant?.view == true && grant?.chat == true }
    var canSendFiles: Bool { phase == .viewing && hasFiles && grant?.allowsFile(.send) == true }
    var canReceiveFiles: Bool { phase == .viewing && hasFiles && grant?.allowsFile(.receive) == true }
    var trackpadAvailable: Bool { hasKeyboardMouse }
    var directTouchAvailable: Bool { hasTouch }
    var canChooseHEVC: Bool { localHEVC && hostAllowsHEVC }
    var canChooseSharp: Bool { localSharp && hostAllowsSharp }
    var canChooseHighMotion: Bool { localHighMotion && hostAllowsHighMotion && codec == .h264 }
    var requestedBitrate: UInt32 { quality.bitrate(for: pictureMode) }
    var controlAvailable: Bool {
        phase == .viewing && foreground && (hasKeyboardMouse || hasTouch || hasGamepad)
            && grant?.control == true && grant?.view == true && ((codec == .h264 && pictureMode == .standard) || hasPicture)
    }
    var activeRoute: String? { current?.route }

    private let backend: ViewerBackend
    private let work = DispatchQueue(label: "dev.streetlight.ios.session", qos: .userInitiated)
    private let chatWork = DispatchQueue(label: "dev.streetlight.ios.chat", qos: .utility)
    private let log = Logger(subsystem: "dev.streetlight.client", category: "video")
    private var current: ViewerAttempt?
    private var watch: Task<Void, Never>?
    private var connectTime: UInt64 = 0
    private var lastReport: UInt64 = 0
    private var firstNegotiation: UInt64 = 0
    private var streamTime: UInt64 = 0
    private var fingerprint: String?
    private var hasDisplaySelection = false
    /// The app the next start asks for. A reconnect clears it: it never relaunches a remote command.
    private var wantedApp: String?
    /// This device's own choices, while a game's settings stand in for them (GAME-12)
    private var everyday: (codec: ViewerCodec, mode: ViewerPictureMode, quality: ViewerQuality)?
    private var hasAppSessions = false
    private var hasViewers = false
    /// The host can give the desktop a monitor of its own that turns with this screen (DESK-2).
    private var hasResizableMonitor = false
    @Published private(set) var ownMonitor = false
    var canChooseOwnMonitor: Bool { hasResizableMonitor }
    /// The host's monitors go dark, which needs the desktop on a monitor of its own (DESK-8).
    @Published private(set) var privacy = PrivacyScreen.off
    var canChoosePrivacy: Bool { hasResizableMonitor && current?.peer?.supportsPrivacyScreen == true }
    /// The picture's room on screen in pixels, and the resize waiting for it to hold
    private var screenPixels: CGSize?
    private var resizeJob: DispatchWorkItem?
    private weak var appsLoaded: ViewerAttempt?
    private var hostAllowsHEVC = false
    private var hostAllowsSharp = false
    private let localSharp: Bool
    private var hostAllowsHighMotion = false
    private let localHEVC: Bool
    private let localHighMotion: Bool
    private let hevcStartupNS: UInt64
    @Published private var hasPicture = false
    private var hasKeyboardMouse = false
    private var hasTouch = false
    private var hasGamepad = false
    private lazy var gamepads = ViewerGamepadInput(emit: { [weak self] event in
        guard let self, self.hasGamepad, self.playsAlong || (self.controlAvailable && self.controlArmed) else { return }
        self.current?.peer?.sendInput(event)
    }, rumble: { [weak self] in
        guard let self, self.playsAlong || (self.controlAvailable && self.controlArmed) else { return [] }
        return self.current?.peer?.takeRumble() ?? []
    })
    private var hasClipboard = false
    /// Formatted text and pictures too (DESK-3)
    @Published private(set) var hasRichClipboard = false
    private var hasChat = false
    private var hasFiles = false
    /// Files to and from the desktop, kept through a reconnect (DESK-4)
    let files = ViewerFileTransfers()
    private var clipboardRequest: ClipboardFlight?
    @Published private var foreground = false
    private var recovery: Recovery?
    private var retryTask: Task<Void, Never>?
    private let retryDelays: [Duration]

    init(backend: ViewerBackend = .live, retryDelays: [Duration] = [.seconds(1), .seconds(2), .seconds(4), .seconds(8), .seconds(15), .seconds(30)],
         localHEVC: Bool = ViewerCodec.canDecodeHEVC, hevcStartupNS: UInt64 = 5_000_000_000,
         localHighMotion: Bool = ViewerPictureMode.canTryHighMotion, localSharp: Bool = FullChroma.decodes) {
        self.backend = backend
        self.retryDelays = retryDelays
        self.localHEVC = localHEVC
        self.localSharp = localSharp
        self.hevcStartupNS = hevcStartupNS
        self.localHighMotion = localHighMotion
    }

    func recordDecoderCapabilities() {
        log.info("Hardware decode availability: H.264=\(VTIsHardwareDecodeSupported(kCMVideoCodecType_H264)), HEVC=\(VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC))")
    }
    deinit {
        watch?.cancel()
        retryTask?.cancel()
        clipboardRequest?.cancel()
        if let current {
            current.invalidate(interrupt: true)
            work.async { current.drain() }
        }
    }

    func reload() {
        work.async { [backend, weak self] in
            let result = Result { try backend.saved() }
            DispatchQueue.main.async {
                guard let self else { return }
                switch result {
                case let .success(hosts): self.saved = hosts
                case let .failure(error): if self.phase == .hosts { self.issue = error.localizedDescription }
                }
            }
        }
    }

    /// Nothing answers a wake packet: the desktop shows up under Nearby once it's awake.
    func wake(_ entry: SavedViewerHost) {
        guard phase == .hosts else { return }
        (issue, hostNote) = (nil, "Waking \(entry.title)…")
        let device = UIDevice.current.userInterfaceIdiom == .pad ? "Streetlight iPad" : "Streetlight iPhone"
        let name = Self.clientName(device)
        // Not on `work`: looking for another desktop to ask takes seconds, and connecting needn't wait.
        DispatchQueue.global(qos: .userInitiated).async { [backend, weak self] in
            let result = Result { try backend.wake(entry.fingerprint, name) }
            DispatchQueue.main.async {
                guard let self else { return }
                switch result {
                case let .success(through):
                    self.hostNote = "Asked \(entry.title) to wake" + (through.map { ", through \($0)" } ?? "") + ". Give it a moment, then connect."
                case let .failure(error):
                    self.hostNote = nil
                    if self.phase == .hosts { self.issue = error.localizedDescription }
                }
            }
        }
    }

    func testNetwork(_ entry: SavedViewerHost) {
        guard phase == .hosts else { return }
        (issue, hostNote) = (nil, "Testing the network to \(entry.title)…")
        let name = Self.clientName(UIDevice.current.userInterfaceIdiom == .pad ? "Streetlight iPad" : "Streetlight iPhone")
        DispatchQueue.global(qos: .userInitiated).async { [backend, weak self] in
            let result = Result { try backend.testNetwork(entry.fingerprint, name) }
            DispatchQueue.main.async {
                guard let self, self.phase == .hosts else { return }
                switch result {
                case let .success(test): self.hostNote = "\(entry.title): \(test.summary)"
                case let .failure(error): (self.hostNote, self.issue) = (nil, error.localizedDescription)
                }
            }
        }
    }

    func forget(_ entry: SavedViewerHost) { changeTrust { try $0.forget(entry.fingerprint) } }
    func resetTrust() { changeTrust { try $0.reset() } }

    @discardableResult
    func edit(_ entry: SavedViewerHost, alias: String, address: String) -> Bool {
        guard phase == .hosts else { return false }
        let alias = alias.trimmingCharacters(in: .whitespacesAndNewlines)
        let address = address.trimmingCharacters(in: .whitespacesAndNewlines)
        guard alias.utf8.count <= 80, alias.rangeOfCharacter(from: .controlCharacters) == nil else {
            issue = "Enter a shorter desktop name without control characters."
            return false
        }
        let normalized = address.isEmpty ? "" : ViewerAddress.normalize(address)
        guard let normalized else {
            issue = "Enter a valid preferred address or leave it blank."
            return false
        }
        changeTrust { try $0.edit(entry.fingerprint, alias, normalized) }
        return true
    }

    private func changeTrust(_ change: @escaping @Sendable (ViewerBackend) throws -> Void) {
        guard phase == .hosts else { return }
        issue = nil
        work.async { [backend, weak self] in
            let result = Result { try change(backend); return try backend.saved() }
            DispatchQueue.main.async {
                guard let self else { return }
                switch result {
                case let .success(hosts): self.saved = hosts
                case let .failure(error): self.issue = error.localizedDescription
                }
            }
        }
    }

    func connect(address text: String, expected: String? = nil) {
        guard phase == .hosts else { return }
        if PairingLink.isLink(text) { return accept(text) }
        guard let route = ViewerAddress.normalize(text) else {
            issue = "Enter a host name, IPv4 address, or bracketed IPv6 address, optionally with a port."
            return
        }
        address = text
        phase = .connecting
        issue = nil
        hostNote = nil
        dial(route, expected: expected)
    }

    /// Pairs by a host's link (TRUST-2), then connects as to any saved desktop.
    private func accept(_ link: String) {
        address = ""
        phase = .connecting
        issue = nil
        hostNote = nil
        let attempt = ViewerAttempt(route: "", expected: nil)
        current = attempt
        let name = Self.clientName(UIDevice.current.userInterfaceIdiom == .pad ? "Streetlight iPad" : "Streetlight iPhone")
        work.async { [weak self] in
            let result = Result { try PairingLink.accept(link, name: name, directory: ViewerIdentity.directory().path) }
            DispatchQueue.main.async {
                guard let self, self.current === attempt else { return }
                switch result {
                case let .success(host): self.dial(host.address, expected: host.fingerprint)
                case let .failure(error): self.end(error.localizedDescription)
                }
            }
        }
    }

    private func dial(_ route: String, expected: String?) {
        let attempt = ViewerAttempt(route: route, expected: expected)
        connectTime = DispatchTime.now().uptimeNanoseconds
        current = attempt
        let device = UIDevice.current.userInterfaceIdiom == .pad ? "Streetlight iPad" : "Streetlight iPhone"
        let name = Self.clientName(device)
        work.async { [backend, weak self] in
            guard !attempt.isCancelled else { return }
            let result = Result {
                let (peer, welcome) = try backend.connect(route, expected, name)
                return attempt.install(peer) ? welcome : nil
            }
            DispatchQueue.main.async {
                guard let self, self.current === attempt else { return }
                switch result {
                case let .success(welcome?): self.didConnect(welcome, attempt: attempt)
                case .success(nil): break
                case let .failure(error):
                    if self.recovery != nil, (error as? ViewerConnectFailure)?.retryable == true {
                        self.scheduleRecovery()
                    } else { self.end(error.localizedDescription) }
                }
            }
        }
    }

    static func clientName(_ device: String) -> String {
        #if DEBUG && targetEnvironment(simulator)
        let arguments = ProcessInfo.processInfo.arguments
        for audience in ["guest-chat", "guest-no-chat"] where arguments.contains("--test-\(audience)") {
            return "\(device) \(audience)"
        }
        #endif
        return device
    }

    private func didConnect(_ welcome: ViewerWelcome, attempt: ViewerAttempt) {
        host = welcome.host_name
        fingerprint = welcome.host_fingerprint
        hasDisplaySelection = welcome.capabilities?.displaySelection == true
        let codecs = Set(welcome.capabilities?.codecs ?? [])
        hostAllowsHEVC = codecs.contains(ViewerCodec.h264.rawValue) && codecs.contains(ViewerCodec.hevc.rawValue)
        hostAllowsHighMotion = codecs.contains(ViewerCodec.h264.rawValue)
        hostAllowsSharp = codecs.contains(ViewerCodec.h264.rawValue) && welcome.capabilities?.fullChroma == true
        if pictureMode == .highMotion && !canChooseHighMotion {
            pictureMode = .standard
            motionNotice = "This route does not offer higher-motion playback. Using standard playback."
        }
        if codec == .hevc && !canChooseHEVC {
            codec = .h264
            codecNotice = "This route no longer offers HEVC with H.264 fallback. Using H.264."
        }
        if codec == .sharp && !canChooseSharp {
            codec = .h264
            codecNotice = "This host no longer offers Sharp text. Using H.264."
        }
        hasKeyboardMouse = welcome.capabilities?.keyboard_mouse == true
        hasTouch = welcome.capabilities?.touch == true
        hasGamepad = welcome.capabilities?.gamepad == true
        hasClipboard = welcome.capabilities?.textClipboard == true
        hasRichClipboard = hasClipboard && welcome.capabilities?.richClipboard == true
        hasChat = welcome.capabilities?.sessionChat == true
        hasViewers = welcome.capabilities?.multiViewer == true
        hasAppSessions = welcome.capabilities?.appSessions == true
        hasResizableMonitor = welcome.capabilities?.resizableMonitor == true
        if !hasResizableMonitor { (ownMonitor, privacy) = (false, .off) }
        hasFiles = welcome.capabilities?.fileExchange == true
        if !hasTouch { inputMode = .trackpad }
        else if !hasKeyboardMouse { inputMode = .directTouch }
        if recovery != nil && !welcome.paired {
            end("The desktop no longer remembers this device. Connect manually to request approval again.")
            return
        }
        if welcome.paired {
            start(attempt)
            return
        }
        let code = backend.makePIN()
        guard code.utf8.count == 4, code.utf8.allSatisfy({ (48...57).contains($0) }) else {
            end("Could not generate a pairing PIN.")
            return
        }
        pin = code
        phase = .pairing
        work.async { [backend, weak self] in
            guard !attempt.isCancelled, let peer = attempt.peer else { return }
            let result = Result {
                guard try peer.pair(code) else { throw CoreError("The desktop rejected the PIN or denied pairing.") }
                // Remember the authenticated route as well as Rust's verified resolved address.
                // A host that chose Allow Once will still require approval on the next connection.
                if attempt.expected == nil && !attempt.isCancelled {
                    let profile = try backend.saved().first { $0.fingerprint == welcome.host_fingerprint }
                    if profile?.preferred_addr == nil {
                        try backend.edit(welcome.host_fingerprint, profile?.display_name ?? "", attempt.route)
                    }
                }
            }
            DispatchQueue.main.async {
                guard let self, self.current === attempt else { return }
                self.pin = ""
                switch result {
                case .success: self.start(attempt)
                case let .failure(error): self.end(error.localizedDescription)
                }
            }
        }
    }

    private func start(_ attempt: ViewerAttempt, replacing: Bool = false, requested: RemoteDisplayTarget? = nil) {
        pauseControl()
        watch?.cancel()
        watch = nil
        media?.deactivate()
        clearPicture()
        let media = ViewerMedia(codec: codec, pictureMode: pictureMode) { [weak attempt] in attempt?.peer?.requestKeyframe() }
        self.media = media
        media.view.show(pacing, fps: pictureMode.fps)
        attempt.peer?.setPacing(pacing)
        phase = .starting
        firstNegotiation = DispatchTime.now().uptimeNanoseconds
        let hasDisplaySelection = hasDisplaySelection
        let wanted = requested ?? displayTarget
        let quality = quality
        let wantedApp = wantedApp
        let privacy = privacy
        let fit = ownMonitor ? screenPixels.flatMap(pictureMode.fit) : nil
        // Back after a dropout: into the same game if the host kept it, never relaunching one.
        let resume = wantedApp == nil && hasAppSessions ? recovery?.app : nil
        work.async { [weak self] in
            guard !attempt.isCancelled, let peer = attempt.peer else { return }
            var app = wantedApp
            let result = Result {
                // The previous receiver must leave all native callbacks before
                // a replacement attaches to this same authenticated transport.
                if replacing { peer.stop() }
                peer.setPrivacyScreen(privacy)
                if let resume, ((try? peer.appSession(quit: nil)) ?? nil)?.resumes(resume) == true { app = resume }
                if let app {
                    let format = try peer.start(media, app: app, quality: quality)
                    return (format, RemoteDisplayList?.none, RemoteDisplayTarget?.none, false)
                }
                if let fit {
                    let format = try peer.start(media, ownMonitor: fit, quality: quality)
                    return (format, RemoteDisplayList?.none, RemoteDisplayTarget?.none, false)
                }
                let displays = hasDisplaySelection ? try peer.displays() : nil
                let target = wanted.flatMap { displays?.allows($0) == true ? $0 : nil } ?? displays?.defaultTarget
                let changed = wanted != nil && wanted != target
                let format = try peer.start(media, target: target, quality: quality)
                return (format, displays, target, changed)
            }
            DispatchQueue.main.async { [app] in
                guard let self, self.current === attempt, self.media === media else { return }
                switch result {
                case let .success((format, displays, target, changed)):
                    self.format = format
                    self.displayList = displays
                    self.displayTarget = target
                    self.touchEditing = false
                    self.runningApp = app
                    self.loadTouchLayout()
                    self.wantedApp = app // A codec fallback restarts the same thing.
                    if let app, let game = self.hostGame, game.id != app { self.hostGame = nil }
                    self.loadApps(attempt)
                    self.pictureNotice = changed ? "The selected display is no longer shared. Showing the host’s default in view-only mode." : nil
                    self.grant = attempt.peer?.grant
                    media.audio.setGrant(self.grant?.audio != false)
                    self.audioStatus = media.audio.status
                    self.phase = .viewing
                    if let peer = attempt.peer, let fingerprint = self.fingerprint {
                        self.files.streamStarted(peer, media: media, host: fingerprint)
                    }
                    self.log.info("\(media.codec.label) SDR \(format.width)x\(format.height)@\(format.fps)")
                    self.observe(attempt, media)
                    // Others can ask this device to watch only while it follows the room.
                    if self.hasViewers { self.roomAction { try $0.followViewers() } }
                case let .failure(error):
                    if error.localizedDescription.contains("host busy"), self.hasViewers, app == nil, !replacing {
                        // Another viewer has the desktop: this device can ask it to let it watch.
                        media.deactivate()
                        self.media = nil
                        self.phase = .busy
                    } else if self.recovery != nil, attempt.peer?.reconnectable == true {
                        self.scheduleRecovery()
                    } else if !self.fallbackToH264(attempt, media, reason: "\(media.codec.label) rejected the negotiated format.")
                                && !self.fallbackFromHighMotion(attempt, media, reason: "The higher-motion format was not supported.") {
                        // Shown with the reason, and off for the next connection
                        self.privacy = .off
                        self.end(error.localizedDescription)
                    }
                }
            }
        }
    }

    /// Asks the viewer in control to let this device watch (DESK-6).
    func askToWatch() {
        guard phase == .busy, let attempt = current else { return }
        codec = codec == .sharp ? .h264 : codec
        let media = ViewerMedia(codec: codec, pictureMode: pictureMode) { [weak attempt] in attempt?.peer?.requestKeyframe() }
        self.media = media
        phase = .asking
        let quality = quality
        let fullChroma = localSharp
        work.async { [weak self] in
            guard !attempt.isCancelled, let peer = attempt.peer else { return }
            let result = Result { try peer.watch(media, quality: quality, fullChroma: fullChroma) }
            DispatchQueue.main.async {
                guard let self, self.current === attempt, self.media === media else { return }
                switch result {
                case let .success(format):
                    self.format = format
                    self.runningApp = nil
                    self.grant = attempt.peer?.grant
                    media.audio.setGrant(self.grant?.audio != false)
                    self.audioStatus = media.audio.status
                    self.phase = .viewing
                    if let peer = attempt.peer, let fingerprint = self.fingerprint {
                        self.files.streamStarted(peer, media: media, host: fingerprint)
                    }
                    self.log.info("Watching \(format.width)x\(format.height)@\(format.fps)")
                    self.observe(attempt, media)
                case let .failure(error): self.end(error.localizedDescription)
                }
            }
        }
    }

    /// Whether the PC can have this device's microphone; only the viewer in control may use it.
    var microphoneOffered: Bool { current?.peer?.supportsMicrophone == true && grant?.control == true }

    /// Turns this device's microphone on for the PC, or off (GAME-10). The host is told first, and shows it.
    func toggleMicrophone() {
        guard phase == .viewing, let peer = current?.peer, !microphoneBusy else { return }
        microphoneBusy = true
        if microphoneOn {
            endMicrophone()
            chatWork.async { [weak self] in
                try? peer.setMicrophone(false)
                DispatchQueue.main.async { self?.microphoneBusy = false }
            }
            return
        }
        MicrophoneCapture.authorize { [weak self] allowed in
            guard let self else { return }
            guard allowed else { return self.microphoneFailed(MicrophoneError.refused) }
            self.chatWork.async { [weak self] in
                let result = Result { try peer.setMicrophone(true) }
                DispatchQueue.main.async { self?.microphoneAnswered(result, from: peer) }
            }
        }
    }

    private func microphoneAnswered(_ result: Result<Void, Error>, from peer: ViewerPeer) {
        do {
            try result.get()
            // The stream may have ended meanwhile, and the microphone with it.
            guard phase == .viewing, current?.peer === peer else { microphoneBusy = false; return }
            try media?.audio.setMicrophone(true)
            microphone = try MicrophoneCapture { [weak peer] in peer?.pushMicrophone($0) }
            microphoneOn = true
            microphoneBusy = false
            let timer = Timer(timeInterval: 0.25, repeats: true) { [weak self, weak peer] _ in
                MainActor.assumeIsolated {
                    guard let self else { return }
                    guard let peer, peer.microphone else { return self.endMicrophone() }
                    guard self.microphone?.goesOn() != true else { return }
                    self.endMicrophone()
                    self.chatWork.async { try? peer.setMicrophone(false) }
                }
            }
            RunLoop.main.add(timer, forMode: .common)
            microphoneTimer = timer
        } catch {
            endMicrophone()
            chatWork.async { try? peer.setMicrophone(false) }
            microphoneFailed(error)
        }
    }

    private func microphoneFailed(_ error: Error) {
        microphoneBusy = false
        let note = error.localizedDescription
        recordingNote = note
        DispatchQueue.main.asyncAfter(deadline: .now() + 6) { [weak self] in if self?.recordingNote == note { self?.recordingNote = nil } }
    }

    /// Stops recording. The host turned the microphone off, or is told to.
    private func endMicrophone() {
        microphoneTimer?.invalidate()
        microphoneTimer = nil
        guard microphone != nil || microphoneOn else { return }
        microphone?.stop()
        microphone = nil
        microphoneOn = false
        try? media?.audio.setMicrophone(false)
    }

    /// Starts saving the stream into this app's folder in Files, or stops (DESK-15).
    func toggleRecording() {
        guard phase == .viewing, let peer = current?.peer else { return }
        if recording != nil {
            recordingTimer?.invalidate()
            chatWork.async { [weak self] in
                let done = peer.stopRecording()
                DispatchQueue.main.async { self?.finishRecording(done ?? self?.recording) }
            }
            return
        }
        let folder = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
        let url = folder.appendingPathComponent(RecordingStatus.fileName(host: host.isEmpty ? "desktop" : host))
        do {
            try peer.startRecording(url)
            recording = .starting
            recordingNote = nil
            let timer = Timer(timeInterval: 0.5, repeats: true) { [weak self] _ in MainActor.assumeIsolated { self?.pollRecording() } }
            RunLoop.main.add(timer, forMode: .common)
            recordingTimer = timer
        } catch { recordingNote = error.localizedDescription }
    }

    private func pollRecording() {
        guard recording != nil, let peer = current?.peer else { finishRecording(recording); return }
        if let now = peer.recordingStatus, now.error == nil { recording = now; return }
        // Stopped with the stream, or by an error: the files so far stay.
        finishRecording(peer.stopRecording() ?? recording)
    }

    private func finishRecording(_ done: RecordingStatus?) {
        recordingTimer?.invalidate()
        recordingTimer = nil
        if recording != nil, let note = done?.saved {
            recordingNote = note + " It's in the Files app, under Streetlight."
            DispatchQueue.main.asyncAfter(deadline: .now() + 8) { [weak self] in
                if self?.recordingNote?.hasPrefix(note) == true { self?.recordingNote = nil }
            }
        }
        recording = nil
    }

    func answer(_ ask: ViewerRoom.Ask, allow: Bool) { roomAction { try $0.answer(ask.id, allow: allow) } }
    func giveControl(_ viewer: ViewerRoom.Viewer) { roomAction { try $0.giveControl(to: viewer.id) } }
    func askControl() { roomAction { try $0.askControl() } }
    func askToPlay() { roomAction { try $0.askToPlay() } }
    func letPlay(_ viewer: ViewerRoom.Viewer, _ play: Bool) { roomAction { try $0.letPlay(viewer.id, play) } }

    private func roomAction(_ act: @escaping @Sendable (any ViewerPeer) throws -> ViewerRoom) {
        guard let attempt = current else { return }
        chatWork.async { [weak self] in
            guard let peer = attempt.peer else { return }
            let result = Result { try act(peer) }
            DispatchQueue.main.async {
                guard let self, self.current === attempt else { return }
                switch result {
                case let .success(room): self.noteRoom(room)
                case let .failure(error): self.roomMessage = error.localizedDescription
                }
            }
        }
    }

    private func noteRoom(_ now: ViewerRoom) {
        // Control went to another viewer: this device's input stops.
        if room?.inControl == true && !now.inControl { pauseControl() }
        room = now
        roomMessage = nil
        playAlong()
    }

    /// While this device watches and may play (GAME-13), its controllers go to the host, and
    /// nothing else: the core lets only those through.
    private func playAlong() {
        let on = phase == .viewing && foreground && hasGamepad && !controlArmed && room?.playsAlong == true
        if on == playsAlong { return }
        if on {
            guard current?.peer?.armInput() == true else { return }
            playsAlong = true
            loadTouchLayout()
            gamepads.start()
        } else {
            playsAlong = false
            if !controlArmed {
                gamepads.stop()
                current?.peer?.pauseInput()
            }
        }
    }

    private func observe(_ attempt: ViewerAttempt, _ media: ViewerMedia) {
        lastReport = DispatchTime.now().uptimeNanoseconds
        let streamStarted = lastReport
        streamTime = streamStarted
        watch = Task { [weak self] in
            while !Task.isCancelled {
                do { try await Task.sleep(for: .milliseconds(150)) } catch { return }
                guard let self, self.current === attempt, self.media === media, self.phase == .viewing else { return }
                if let reason = attempt.peer?.stopReason {
                    if self.foreground, attempt.peer?.reconnectable == true, let fingerprint = self.fingerprint {
                        if self.recovery == nil {
                            let entry = self.saved.first { $0.fingerprint == fingerprint }
                            let routes = [attempt.route, entry?.preferred_addr, entry?.last_addr]
                                .compactMap { $0 }.compactMap(ViewerAddress.normalize)
                                .reduce(into: [String]()) { routes, route in
                                    if !routes.contains(route) { routes.append(route) }
                                }
                            self.recovery = Recovery(fingerprint: fingerprint, routes: routes, app: self.runningApp)
                        }
                        self.scheduleRecovery()
                    } else { self.end(reason) }
                    return
                }
                let grant = attempt.peer?.grant
                if grant != self.grant {
                    if grant?.view != true || grant?.control != true { self.pauseControl() }
                    if self.grant?.clipboard_read == true && grant?.clipboard_read != true
                        || self.grant?.clipboard_write == true && grant?.clipboard_write != true {
                        self.closeClipboard()
                    }
                    self.grant = grant
                    media.audio.setGrant(grant?.audio != false)
                }
                let audioStatus = media.audio.status
                if audioStatus != self.audioStatus { self.audioStatus = audioStatus }
                let lock = attempt.peer?.lockMessage
                if lock != self.lockMessage { self.lockMessage = lock }
                if self.hasViewers, let peer = attempt.peer {
                    self.playAlong()
                    if let now = peer.viewers, now != self.room { self.noteRoom(now) }
                    // The stream this device watches went on at another size, under new keys; the
                    // media takes the new epoch, which files and chat read.
                    if self.room?.inControl == false, let stream = peer.followStream(), let format = self.format,
                       stream.width > 0, (stream.width, stream.height) != (format.width, format.height) {
                        self.format = ViewerFormat(width: stream.width, height: stream.height, fps: format.fps, codec: format.codec,
                                                   color: format.color, audio_channels: format.audio_channels,
                                                   audio_sample_rate: format.audio_sample_rate)
                    }
                }
                if self.grant?.view == false {
                    self.end("The desktop revoked viewing access.")
                    return
                }
                let now = DispatchTime.now().uptimeNanoseconds
                if !self.hasPicture {
                    let ready: Bool
                    if #available(iOS 17.4, *) { ready = media.firstFrameReady }
                    else { ready = media.rendererIsProcessing }
                    if ready {
                        self.hasPicture = true
                        self.recovery = nil
                        if #available(iOS 17.4, *) {
                            let elapsed = Int((now - self.connectTime) / 1_000_000)
                            self.firstFrameMS = elapsed
                            self.log.info("First frame ready: \((now - self.firstNegotiation) / 1_000_000) ms from stream request, \(elapsed) ms from connect")
                        }
                    } else if media.codec == .h264 && media.pictureMode == .standard && now - streamStarted > 12_000_000_000 {
                        self.end("The stream connected, but no decodable picture arrived.")
                        return
                    }
                }
                if media.codec != .h264 && (media.formatRejected || (!self.hasPicture && now - streamStarted >= self.hevcStartupNS)) {
                    let reason = media.formatRejected ? "The \(media.codec.label) picture format is unsupported."
                        : "No usable \(media.codec.label) picture arrived."
                    if !self.fallbackToH264(attempt, media, reason: reason, confirmedStartupFailure: true) {
                        self.end(reason)
                    }
                    return
                }
                if media.pictureMode == .highMotion && (media.formatRejected || (!self.hasPicture && now - streamStarted >= 5_000_000_000)) {
                    if !self.fallbackFromHighMotion(attempt, media, reason: "Higher-motion video did not start.", confirmedStartupFailure: true) {
                        self.end("Higher-motion video did not start.")
                    }
                    return
                }
                if now - self.lastReport >= 1_000_000_000 {
                    self.lastReport = now
                    let metrics = await media.performance()
                    guard self.current === attempt, self.media === media else { return }
                    attempt.peer?.reportPlayback(shown: metrics?.presented ?? 0, errors: max(media.errorCount, metrics?.corrupted ?? 0))
                    self.network = attempt.peer?.networkStats
                    if let metrics { self.presented = max(self.presented ?? 0, metrics.presented) }
                    self.decodeErrors = max(self.decodeErrors, media.errorCount, metrics?.corrupted ?? 0)
                }
            }
        }
    }

    func selectCodec(_ requested: ViewerCodec) {
        guard phase == .viewing, requested != codec, let current else { return }
        guard requested == .h264 || (requested == .hevc && canChooseHEVC) || (requested == .sharp && canChooseSharp) else { return }
        codecNotice = nil
        codec = requested
        if requested != .h264 {
            pictureMode = .standard
            motionNotice = nil
        }
        start(current, replacing: true)
    }

    /// The desktop on a monitor of its own, in this screen's shape, or the host's own screens.
    func selectOwnMonitor(_ on: Bool) {
        guard phase == .viewing, on != ownMonitor, !on || canChooseOwnMonitor, let current else { return }
        ownMonitor = on
        if !on { privacy = .off }
        start(current, replacing: true)
    }

    func selectPrivacy(_ mode: PrivacyScreen) {
        guard phase == .viewing, mode != privacy, mode == .off || canChoosePrivacy, let current else { return }
        privacy = mode
        if mode != .off { ownMonitor = true }
        start(current, replacing: true)
    }

    /// The picture's room on screen, in pixels, as it lays out. A desktop on a monitor of its own
    /// gets that shape once it has held for a moment: turning the iPad turns the monitor, windows
    /// and all.
    func viewResized(_ pixels: CGSize) {
        screenPixels = pixels
        resizeJob?.cancel()
        guard ownMonitor, phase == .viewing, runningApp == nil, let format, let media, let attempt = current,
              let size = media.pictureMode.fit(pixels), size != (format.width, format.height) else { return }
        let job = DispatchWorkItem { [weak self] in
            guard let self, self.current === attempt, self.media === media, self.phase == .viewing,
                  let peer = attempt.peer, peer.resizesDisplay else { return }
            self.work.async { [weak self] in
                let result = Result { try peer.resizeDisplay(size) }
                DispatchQueue.main.async {
                    guard let self, self.current === attempt, self.media === media else { return }
                    switch result {
                    case let .success(format):
                        self.format = format
                        self.log.info("The host's monitor turned to \(format.width)x\(format.height)")
                    case let .failure(error):
                        self.log.info("The host's monitor can't turn with the screen: \(error.localizedDescription)")
                    }
                }
            }
        }
        resizeJob = job
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.4, execute: job)
    }

    func selectPictureMode(_ requested: ViewerPictureMode) {
        guard phase == .viewing, requested != pictureMode, requested == .standard || canChooseHighMotion, let current else { return }
        motionNotice = nil
        pictureMode = requested
        start(current, replacing: true)
    }

    private func fallbackFromHighMotion(_ attempt: ViewerAttempt, _ media: ViewerMedia, reason: String,
                                        confirmedStartupFailure: Bool = false) -> Bool {
        guard pictureMode == .highMotion, media.pictureMode == .highMotion, self.media === media, current === attempt,
              foreground, let peer = attempt.peer, peer.stopReason == nil, peer.grant?.view != false,
              confirmedStartupFailure || media.formatRejected else { return false }
        log.info("Higher-motion playback failed. Requesting 720p at 30 fps.")
        motionNotice = "\(reason) Switched to standard playback."
        pictureMode = .standard
        start(attempt, replacing: true)
        return true
    }

    /// One replacement on the same authenticated peer. Never retry a host stop,
    /// a revoked grant, or an unrelated negotiation failure as a video fallback.
    private func fallbackToH264(_ attempt: ViewerAttempt, _ media: ViewerMedia, reason: String,
                                  confirmedStartupFailure: Bool = false) -> Bool {
        guard codec != .h264, media.codec == codec, self.media === media, current === attempt,
              foreground, let peer = attempt.peer, peer.stopReason == nil, peer.grant?.view != false,
              confirmedStartupFailure || media.formatRejected else { return false }
        log.info("\(media.codec.label) playback failed. Restarting video with H.264.")
        codecNotice = "\(reason) Switched to H.264."
        codec = .h264
        start(attempt, replacing: true)
        return true
    }

    func disconnect() { end() }

    var canTouchPlay: Bool { hasGamepad && (controlAvailable || playsAlong) }
    var touchControlsShown: Bool { phase == .viewing && (touchEditing || (touchControls && hasGamepad && (controlArmed || playsAlong))) }

    private func loadTouchLayout() {
        guard !touchEditing, let peer = current?.peer else { return }
        touchLayout = peer.touchLayout(runningApp ?? "desktop")
    }

    func editTouch(_ on: Bool, save: Bool = false) {
        touchProblem = nil
        if on {
            pauseControl()
            loadTouchLayout()
        } else if save, let peer = current?.peer {
            do { try peer.setTouchLayout(runningApp ?? "desktop", touchLayout) } catch { touchProblem = error.localizedDescription; return }
        }
        touchEditing = on
        if !on { loadTouchLayout() }
    }

    func resetTouchLayout() {
        guard let peer = current?.peer else { return }
        do { try peer.setTouchLayout(runningApp ?? "desktop", nil) } catch { touchProblem = error.localizedDescription; return }
        touchLayout = peer.touchLayout(runningApp ?? "desktop")
    }

    func touched(_ state: ViewerGamepadState) {
        guard hasGamepad, !touchEditing, playsAlong || (controlAvailable && controlArmed), let id = gamepads.numberOnScreen() else { return }
        current?.peer?.sendInput(.touchPad(id, state))
    }

    func toggleControl() {
        if controlArmed { pauseControl(); return }
        guard controlAvailable, current?.peer?.armInput() == true else { return }
        controlArmed = true
        playsAlong = false
        loadTouchLayout()
        if hasGamepad { gamepads.start() }
    }

    func pauseControl() {
        guard controlArmed else { return }
        controlArmed = false
        typing = false
        heldKeys.removeAll()
        if hasGamepad { gamepads.stop() }
        // The worker discards unsent events and releases what was sent.
        current?.peer?.pauseInput()
        playAlong()
    }

    func selectInputMode(_ mode: ViewerInputMode) {
        guard phase == .viewing, grant?.view == true, grant?.control == true, !controlArmed else { return }
        guard mode == .trackpad ? hasKeyboardMouse : hasTouch else { return }
        inputMode = mode
    }

    func key(_ code: UInt16, down: Bool) {
        guard controlArmed, controlAvailable, hasKeyboardMouse else { return }
        let changed = down ? heldKeys.insert(code).inserted : heldKeys.remove(code) != nil
        if changed { current?.peer?.sendInput(.key(code, down)) }
    }

    var takesPen: Bool { hasKeyboardMouse && current?.peer?.supportsPen == true }

    /// The pencil at `point` of the picture, or gone without one.
    func pen(_ pen: ViewerPen, at point: CGPoint?) {
        guard controlArmed, controlAvailable, takesPen else { return }
        guard let point else { current?.peer?.sendInput(.pen(ViewerPen())); return }
        guard let (x, y) = inputPoint(point.x, point.y) else { return }
        var pen = pen
        (pen.x, pen.y, pen.near, pen.erasing) = (x, y, true, erasing)
        current?.peer?.sendInput(.pen(pen))
    }

    var typesText: Bool { hasKeyboardMouse && current?.peer?.supportsText == true }

    /// Shows or hides the on-screen keyboard.
    func setTyping(_ on: Bool) {
        let on = on && controlArmed && controlAvailable && typesText
        if typing != on { typing = on }
    }

    /// Types what makes `new` of `old`, typed just before. A letter or digit with a held Ctrl or
    /// Alt goes as a key, so shortcuts work.
    func type(_ new: String, replacing old: String = "") {
        guard controlArmed, controlAvailable, typesText else { return }
        if !heldKeys.isEmpty, new.hasPrefix(old), new.count == old.count + 1,
           let code = new.last.flatMap(evdevCode(for:)) { return shortcut(code) }
        current?.peer?.sendInput(.text(old, new))
    }

    func shortcut(_ code: UInt16) {
        guard !heldKeys.contains(code) else { return }
        key(code, down: true)
        key(code, down: false)
    }

    @discardableResult
    func point(x: Double, y: Double) -> Bool {
        guard hasKeyboardMouse, let (x, y) = inputPoint(x, y) else { return false }
        current?.peer?.sendInput(.position(x, y))
        return true
    }

    @discardableResult
    func touch(_ id: UInt8, _ phase: ViewerTouchPhase, at point: CGPoint) -> Bool {
        guard inputMode == .directTouch, hasTouch, let (x, y) = inputPoint(point.x, point.y) else { return false }
        current?.peer?.sendInput(.touch(id, phase, x, y))
        return true
    }

    private func inputPoint(_ x: Double, _ y: Double) -> (UInt16, UInt16)? {
        guard controlArmed, controlAvailable, x.isFinite, y.isFinite,
              (0...1).contains(x), (0...1).contains(y) else { return nil }
        if displayTarget == .all, displayList?.containsCompositePoint(x: x, y: y) != true { return nil }
        return (UInt16((x * 65535).rounded()), UInt16((y * 65535).rounded()))
    }

    /// Where the host's pointer is and how it looks (GAME-7)
    var pointerSource: PointerSource? { phase == .viewing ? current?.peer : nil }
    /// A game can take this device's mouse, but not on a picture of several monitors.
    var mouseCanBeTaken: Bool { controlArmed && controlAvailable && hasKeyboardMouse && displayTarget != .all }

    func pointerEvent(_ event: ViewerInputEvent) {
        guard controlArmed, controlAvailable, hasKeyboardMouse else { return }
        switch event {
        case .button, .scroll, .move: current?.peer?.sendInput(event)
        case .key, .touchPad, .position, .touch, .gamepad, .gamepadDisconnected, .text, .pen: break
        }
    }

    func closeClipboard() {
        clipboardRequest?.cancel()
        clipboardRequest = nil
        clipboardBusy = false
        clipboardMessage = nil
    }

    func fileSession() -> ViewerFileSession? {
        guard foreground, canSendFiles || canReceiveFiles, let media, let epoch = media.epoch,
              let peer = current?.peer else { return nil }
        return .init(peer: peer, media: media, epoch: epoch)
    }

    func exchangeChat(_ action: ViewerChatAction) async -> ViewerChatReply? {
        guard !Task.isCancelled, foreground, chatAvailable, let attempt = current, let media,
              let epoch = media.epoch, let peer = attempt.peer else { return nil }
        if case .post(let text) = action, !ViewerChatAction.accepts(text) { return .invalidText }
        let reply: ViewerChatReply? = await withCheckedContinuation { result in
            chatWork.async {
                guard !attempt.isCancelled, media.epoch == epoch else { result.resume(returning: nil); return }
                result.resume(returning: try? peer.chat(action, epoch: epoch))
            }
        }
        guard !Task.isCancelled, foreground, chatAvailable, current === attempt, self.media === media,
              peer.grant?.chat == true else { return nil }
        return reply
    }

    func pasteToDesktop(_ items: [String]) {
        guard clipboardWritable, !clipboardBusy else { return }
        guard items.count == 1, let text = items.first, text.utf8.count <= 64 * 1024, !text.utf8.contains(0) else {
            clipboardMessage = "Choose one plain-text item up to 64 KiB."
            return
        }
        exchangeClipboard(.write(text))
    }

    func exchangeClipboard(_ action: ViewerClipboardAction, copy: @escaping @MainActor (String) -> Void = { _ in }) {
        clipboardFlight(action, { peer, _ in try peer.clipboard(action).map(ClipContent.text) }) { [weak self] result in
            switch (action, result) {
            case (.read, .success(.text(let value)?)):
                copy(value)
                self?.clipboardMessage = "Copied desktop text."
            case (.read, .success): self?.clipboardMessage = "The desktop has no plain text to copy."
            case (.write, .success): self?.clipboardMessage = "Sent text to the desktop clipboard."
            case (_, .failure): self?.clipboardMessage = "Clipboard transfer did not complete."
            }
        }
    }

    /// The desktop's clipboard onto this device's: formatted text and pictures too, when the host
    /// has them (DESK-3).
    func copyFromDesktop() {
        guard hasRichClipboard else {
            return exchangeClipboard(.read) { UIPasteboard.general.string = $0 }
        }
        clipboardFlight(.read, { peer, epoch in try peer.copyClipboard(epoch: epoch) }) { [weak self] result in
            switch result {
            case .success(let content?):
                content.put(on: .general)
                self?.clipboardMessage = "Copied the desktop's \(content.kind)."
            case .success(nil): self?.clipboardMessage = "The desktop clipboard has nothing to copy."
            case .failure: self?.clipboardMessage = "Clipboard transfer did not complete."
            }
        }
    }

    /// What the system paste button handed over, onto the desktop's clipboard.
    func pasteToDesktop(_ providers: [NSItemProvider]) {
        guard hasRichClipboard, clipboardWritable, !clipboardBusy else { return }
        clipboardBusy = true
        Task { [weak self] in
            let content = await ClipContent.pasted(providers)
            guard let self else { return }
            self.clipboardBusy = false
            guard let content else {
                self.clipboardMessage = "Choose text, formatted text or a picture to paste."
                return
            }
            self.clipboardFlight(.write(""), { peer, epoch in try peer.sendClipboard(content, epoch: epoch); return nil }) { [weak self] result in
                switch result {
                case .success: self?.clipboardMessage = "Sent the \(content.kind) to the desktop clipboard."
                case .failure(let error): self?.clipboardMessage = error.localizedDescription
                }
            }
        }
    }

    /// One clipboard exchange at a time, for the stream it began on: its result is dropped if the
    /// stream, the grant or the app's place in front changed meanwhile.
    private func clipboardFlight(_ action: ViewerClipboardAction,
                                 _ exchange: @escaping @Sendable (any ViewerPeer, UInt64) throws -> ClipContent?,
                                 done: @escaping @MainActor (Result<ClipContent?, Error>) -> Void) {
        guard phase == .viewing, foreground, hasClipboard, !clipboardBusy, action.allowed(grant),
              let current, let media else { return }
        pauseControl()
        let request = ClipboardFlight()
        clipboardRequest = request
        clipboardBusy = true
        clipboardMessage = nil
        let epoch = media.epoch ?? 0
        work.async { [weak self] in
            guard request.isActive, !current.isCancelled, media.isActive, let peer = current.peer else { return }
            let result = Result { try exchange(peer, epoch) }
            DispatchQueue.main.async {
                guard let self, self.clipboardRequest === request, self.current === current, self.media === media else { return }
                self.clipboardRequest = nil
                self.clipboardBusy = false
                guard self.foreground, action.allowed(self.grant), action.allowed(peer.grant) else { return }
                done(result)
            }
        }
    }

    func selectDisplay(_ target: RemoteDisplayTarget) {
        guard phase == .viewing, target != displayTarget, displayList?.allows(target) == true,
              let current else { return }
        wantedApp = nil
        useSettings(for: nil)
        start(current, replacing: true, requested: target)
    }

    /// Restart the stream with an app from the host's list, or with the desktop for nil.
    func launch(_ app: RemoteApp?) {
        guard phase == .viewing, app?.id != runningApp, app.map(apps.contains) != false, let current else { return }
        wantedApp = app?.id
        useSettings(for: app?.id)
        start(current, replacing: true)
    }

    /// A game's own settings take over as it starts, and this device's choices come back after.
    private func useSettings(for app: String?) {
        if let own = everyday { (codec, pictureMode, quality) = (own.codec, own.mode, own.quality) }
        everyday = nil
        guard let app, let settings = current?.peer?.gameSettings(app), settings != GameSettings() else { return }
        everyday = (codec, pictureMode, quality)
        if let wanted = settings.codec.flatMap(ViewerCodec.init), wanted == .h264 || (wanted == .hevc && canChooseHEVC) || (wanted == .sharp && canChooseSharp) {
            codec = wanted
            if codec != .h264 { pictureMode = .standard }
        }
        if let size = settings.size {
            pictureMode = canChooseHighMotion && size == [ViewerPictureMode.highMotion.width, ViewerPictureMode.highMotion.height] ? .highMotion : .standard
        }
        if let kbps = settings.bitrate_kbps, let wanted = ViewerQuality.allCases.first(where: { $0.bitrate == kbps }) { quality = wanted }
    }

    /// What a game can have of its own here. The larger picture plays only as H.264.
    var gameChoices: GameChoices? {
        guard let peer = current?.peer else { return nil }
        func picture(_ mode: ViewerPictureMode, _ label: String) -> GameChoices.Picture {
            .init(label: label, size: [mode.width, mode.height], fps: mode.fps)
        }
        return GameChoices(
            pictures: [picture(.standard, "720p at 30")] + (localHighMotion && hostAllowsHighMotion ? [picture(.highMotion, "1080p at 60, H.264")] : []),
            bitrates: ViewerQuality.allCases.map { (label: $0.rawValue.capitalized, kbps: Int($0.bitrate)) },
            codecs: [(ViewerCodec.h264, true), (.hevc, canChooseHEVC)].filter { $0.1 }.map { (label: $0.0.label, name: $0.0.rawValue) },
            load: peer.gameSettings,
            save: { app, settings in
                do { try peer.setGameSettings(app, settings); return nil } catch { return error.localizedDescription }
            })
    }

    /// Asks the host again which game it keeps, for the app grid as it opens.
    func refreshGame() {
        guard hasAppSessions, let current, let peer = current.peer else { return }
        chatWork.async { [weak self] in
            let game = (try? peer.appSession(quit: nil)) ?? nil
            DispatchQueue.main.async {
                guard let self, self.current === current else { return }
                self.hostGame = game
            }
        }
    }

    /// Quits the game the host keeps. If it is on screen here, the desktop comes back first:
    /// leaving the game hands it to the host to keep, and then it is quit.
    func quitGame() {
        guard let game = hostGame, let current, let peer = current.peer else { return }
        if runningApp == game.id { launch(nil) }
        work.async { [weak self] in
            let after = (try? peer.appSession(quit: game.id)) ?? nil
            DispatchQueue.main.async {
                guard let self, self.current === current else { return }
                self.hostGame = after
            }
        }
    }

    private func loadApps(_ attempt: ViewerAttempt) {
        guard appsLoaded !== attempt, let peer = attempt.peer else { return }
        appsLoaded = attempt
        chatWork.async { [weak self] in
            let apps = (try? peer.apps()) ?? []
            let game = (try? peer.appSession(quit: nil)) ?? nil
            DispatchQueue.main.async {
                guard let self, self.current === attempt else { return }
                self.apps = apps
                self.hostGame = game
            }
            // One at a time, behind clipboard and chat; a tile shows its colours until then.
            for app in apps {
                guard let data = peer.artwork(app.id) else { continue }
                DispatchQueue.main.async {
                    guard let self, self.current === attempt, let image = Image(artwork: data) else { return }
                    self.artwork[app.id] = image
                }
            }
        }
    }

    func selectQuality(_ preset: ViewerQuality) {
        guard phase == .viewing, quality != preset, let current else { return }
        quality = preset
        let bitrate = requestedBitrate
        work.async {
            if !current.isCancelled { current.peer?.setBitrate(bitrate) }
        }
    }

    func toggleAudio() {
        guard phase == .viewing, let media, grant?.audio != false else { return }
        media.audio.toggle()
        audioStatus = media.audio.status
    }

    func setForeground(_ active: Bool) {
        if !active && microphoneOn { toggleMicrophone() } // Nobody sees the mark from another app.
        foreground = active
        playAlong()
        if !active { pauseControl(); closeClipboard() }
        if !active && recovery != nil { end() }
    }

    private func scheduleRecovery() {
        guard foreground, var plan = recovery, !plan.routes.isEmpty, plan.attempts < retryDelays.count else {
            end("The connection stayed offline. Try connecting again.")
            return
        }
        let attempt = plan.attempts
        let route = plan.routes[attempt % plan.routes.count]
        plan.attempts += 1
        recovery = plan
        files.streamEnded(keep: true)
        tearDown(graceful: false)
        phase = .reconnecting
        retryTask?.cancel()
        retryTask = Task { [weak self, delay = retryDelays[attempt]] in
            do { try await Task.sleep(for: delay) } catch { return }
            guard !Task.isCancelled, let self, self.foreground, self.recovery?.id == plan.id,
                  self.recovery?.attempts == plan.attempts else { return }
            self.dial(route, expected: plan.fingerprint)
        }
    }

    private func tearDown(graceful: Bool) {
        pauseControl()
        if phase == .viewing {
            let seconds = (DispatchTime.now().uptimeNanoseconds - streamTime) / 1_000_000_000
            log.info("Viewer session ended: \(seconds) s, presented=\(self.presented ?? -1), decoderErrors=\(self.decodeErrors)")
        }
        let old = current
        current = nil
        watch?.cancel()
        watch = nil
        media?.deactivate()
        if let old {
            old.invalidate(interrupt: !graceful)
            work.async { old.drain() }
        }
        media = nil
        displayList = nil
        apps = []
        hostGame = nil
        artwork = [:]
        touchEditing = false
        runningApp = nil
        wantedApp = nil
        appsLoaded = nil
        pictureNotice = nil
        clearPicture()
        pin = ""
    }

    private func clearPicture() {
        closeClipboard()
        hasPicture = false
        format = nil
        network = nil
        lockMessage = nil
        grant = nil
        firstFrameMS = nil
        presented = nil
        decodeErrors = 0
        audioStatus = .unavailable
    }

    private func end(_ message: String? = nil) {
        retryTask?.cancel()
        retryTask = nil
        recovery = nil
        fingerprint = nil
        files.streamEnded(keep: false)
        finishRecording(recording) // Stopping the stream finishes its file.
        endMicrophone()
        tearDown(graceful: phase == .viewing && message == nil)
        displayTarget = nil
        if let own = everyday { quality = own.quality }
        everyday = nil
        codec = .h264
        codecNotice = nil
        pictureMode = .standard
        motionNotice = nil
        inputMode = .trackpad
        room = nil
        roomMessage = nil
        host = ""
        phase = .hosts
        issue = message
        reload()
    }
}
