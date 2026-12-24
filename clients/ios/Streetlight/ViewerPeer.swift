import Foundation
import StreetlightCore
import VideoToolbox

struct ViewerWelcome: Decodable {
    let host_name, host_fingerprint: String
    let paired: Bool
    let capabilities: ViewerCapabilities?

    init(host_name: String, host_fingerprint: String, paired: Bool, capabilities: ViewerCapabilities? = nil) {
        self.host_name = host_name
        self.host_fingerprint = host_fingerprint
        self.paired = paired
        self.capabilities = capabilities
    }
}

struct ViewerCapabilities: Decodable {
    let extensions: [UInt16]
    let codecs: [String]?
    let keyboard_mouse: Bool?
    let touch: Bool?
    let gamepad: Bool?
    var displaySelection: Bool { extensions.contains(1) }
    var textClipboard: Bool { extensions.contains(2) }
    var sessionChat: Bool { extensions.contains(3) }
    var appSessions: Bool { extensions.contains(21) }
    /// The host can give a stream a monitor of its own and resize it (DESK-2).
    var resizableMonitor: Bool { extensions.contains(23) }
    /// Formatted text and pictures on the clipboard too (DESK-3)
    var richClipboard: Bool { extensions.contains(9) }
    /// H.264 4:4:4 from the host's CPU, for Sharp text (DESK-5)
    var fullChroma: Bool { extensions.contains(8) }
    var fileExchange: Bool { extensions.contains(4) }
    /// Input with no picture (DESK-14)
    var inputOnly: Bool { extensions.contains(17) }
    /// More than one viewer: others can ask to watch, and control moves between them (DESK-6).
    var multiViewer: Bool { extensions.contains(24) }

    init(extensions: [UInt16], keyboard_mouse: Bool? = nil, touch: Bool? = nil, gamepad: Bool? = nil,
         codecs: [String]? = nil) {
        self.extensions = extensions
        self.codecs = codecs
        self.keyboard_mouse = keyboard_mouse
        self.touch = touch
        self.gamepad = gamepad
    }
}

enum ViewerCodec: String, Sendable {
    case h264 = "H264"
    case hevc = "Hevc"
    /// Sharp text (DESK-5): H.264 High 4:4:4, full colour detail for text, encoded on the host's CPU
    case sharp = "H264444"

    var label: String {
        switch self {
        case .h264: "H.264"
        case .hevc: "HEVC"
        case .sharp: "Sharp text"
        }
    }
    var rendererCodec: VideoRenderer.Codec { self == .hevc ? .hevc : .h264 }

    static var canDecodeHEVC: Bool {
        #if DEBUG && targetEnvironment(simulator)
        // This exercises negotiation in development simulators even if their
        // VideoToolbox implementation does not report a hardware decoder.
        if ProcessInfo.processInfo.arguments.contains("--test-hevc") { return true }
        #endif
        return VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC)
    }
}

enum ViewerInputEvent: Equatable {
    case key(UInt16, Bool)
    case position(UInt16, UInt16)
    /// Relative, for the trackpad screen (DESK-14)
    case move(Int32, Int32)
    case button(UInt8, Bool)
    case scroll(Int32, Int32)
    case touch(UInt8, ViewerTouchPhase, UInt16, UInt16)
    case gamepad(UInt8, ViewerGamepadState)
    case gamepadDisconnected(UInt8)
    /// The on-screen controller's (GAME-6)
    case touchPad(UInt8, ViewerGamepadState)
    /// What makes the second text of the first, typed just before (DESK-11)
    case text(String, String)
    case pen(ViewerPen)
}

/// A pencil near or on the picture (DESK-12); the default is one that has gone.
struct ViewerPen: Equatable {
    var x: UInt16 = 0, y: UInt16 = 0
    var pressure: UInt16 = 0
    /// Degrees its top leans to the right, and towards the viewer
    var tiltX: Int8 = 0, tiltY: Int8 = 0
    var near = false, touching = false, erasing = false

    /// From the pencil's angle above the screen, and the direction its top points, clockwise from right
    static func tilt(altitude: Double, azimuth: Double) -> (Int8, Int8) {
        let lean = 1 / tan(min(max(altitude, 0.01), .pi / 2))
        func degrees(_ part: Double) -> Int8 { Int8((atan(part * lean) * 180 / .pi).rounded()) }
        return (degrees(cos(azimuth)), degrees(sin(azimuth)))
    }
}

enum ViewerTouchPhase: UInt8 { case down, move, up }

enum ViewerInputMode: Hashable { case trackpad, directTouch }

enum ViewerPictureMode: Equatable, Sendable {
    case standard, highMotion

    var width: Int { self == .highMotion ? 1920 : 1280 }
    var height: Int { self == .highMotion ? 1080 : 720 }
    var fps: Int { self == .highMotion ? 60 : 30 }

    /// A monitor for the host in this screen's shape, as large as this mode plays: turned with
    /// the screen, so a desktop of its own stays sharp (DESK-2). Even pixels; nil for no screen.
    func fit(_ pixels: CGSize) -> (Int, Int)? {
        guard pixels.width >= 64, pixels.height >= 64 else { return nil }
        let landscape = pixels.width >= pixels.height
        let long = max(pixels.width, pixels.height), short = min(pixels.width, pixels.height)
        let scale = min(1, CGFloat(width) / long, CGFloat(height) / short)
        let a = Int((long * scale).rounded(.down)) & ~1, b = Int((short * scale).rounded(.down)) & ~1
        return landscape ? (a, b) : (b, a)
    }

    static var canTryHighMotion: Bool {
        #if DEBUG && targetEnvironment(simulator)
        if ProcessInfo.processInfo.arguments.contains("--test-high-motion") { return true }
        #endif
        return VTIsHardwareDecodeSupported(kCMVideoCodecType_H264)
    }
}

enum ViewerQuality: String, CaseIterable {
    case economy, balanced, sharp
    var bitrate: UInt32 {
        switch self {
        case .economy: 2500
        case .balanced: 6000
        case .sharp: 10000
        }
    }
    func bitrate(for mode: ViewerPictureMode) -> UInt32 { mode == .highMotion ? bitrate * 2 : bitrate }
}

struct ViewerGrant: Decodable, Equatable {
    let view, control, audio: Bool
    let clipboard_read: Bool?
    let clipboard_write: Bool?
    let chat: Bool?
    let file_send: Bool?
    let file_receive: Bool?

    init(view: Bool, control: Bool, audio: Bool, clipboard_read: Bool? = nil, clipboard_write: Bool? = nil, chat: Bool? = nil,
         file_send: Bool? = nil, file_receive: Bool? = nil) {
        self.view = view
        self.control = control
        self.audio = audio
        self.clipboard_read = clipboard_read
        self.clipboard_write = clipboard_write
        self.chat = chat
        self.file_send = file_send
        self.file_receive = file_receive
    }

    func allowsFile(_ direction: ViewerFileDirection) -> Bool {
        view && (direction == .send ? file_receive == true : file_send == true)
    }
}

enum ViewerClipboardAction: Equatable, Sendable {
    case read, write(String)

    func allowed(_ grant: ViewerGrant?) -> Bool {
        guard grant?.view == true else { return false }
        return switch self {
        case .read: grant?.clipboard_read == true
        case .write: grant?.clipboard_write == true
        }
    }
}

struct ViewerFormat: Decodable, Equatable {
    let width, height, fps: Int
    let codec, color: String
    let audio_channels, audio_sample_rate: Int

    func isSupported(as expected: ViewerCodec) -> Bool {
        guard codec == expected.rawValue, color == "Sdr709", width > 0, height > 0, fps > 0 else { return false }
        switch expected {
        case .h264, .sharp: return max(width, height) <= 1920 && min(width, height) <= 1080 && fps <= 60
        case .hevc: return max(width, height) <= 1280 && min(width, height) <= 720 && fps <= 30
        }
    }
}

struct SavedViewerHost: Decodable, Identifiable {
    let fingerprint, name, last_addr: String
    let display_name, preferred_addr: String?
    let last_used: UInt64?
    var wake_targets: [WakeAddress]? = nil
    struct WakeAddress: Decodable {}
    /// It has said how to wake it (REACH-1).
    var wakes: Bool { !(wake_targets ?? []).isEmpty }
    var id: String { fingerprint }
    var title: String { display_name ?? name }
    var address: String { preferred_addr ?? last_addr }
}

struct ViewerNetworkStats: Decodable {
    let rtt_ms: Double
    let frames_lost: UInt64
    let video_frames_delivered: UInt64?
    let max_video_gap_ms: Double?
    var health: StreamHealth?
}

struct ViewerConnectFailure: LocalizedError {
    let message: String
    let retryable: Bool
    var errorDescription: String? { message }
}

protocol ViewerPeer: PointerSource, Sendable {
    func pair(_ pin: String) throws -> Bool
    func displays() throws -> RemoteDisplayList
    func start(_ media: ViewerMedia, target: RemoteDisplayTarget?, quality: ViewerQuality) throws -> ViewerFormat
    func setBitrate(_ kbps: UInt32)
    func armInput() -> Bool
    func pauseInput()
    func sendInput(_ event: ViewerInputEvent)
    func takeRumble() -> [ViewerRumble]
    func clipboard(_ action: ViewerClipboardAction) throws -> String?
    func chat(_ action: ViewerChatAction, epoch: UInt64) throws -> ViewerChatReply
    func offeredFile(epoch: UInt64) throws -> ViewerFileOffer?
    func sendFile(at url: URL, epoch: UInt64, run: ViewerFileRun) throws
    func receiveFile(_ offer: ViewerFileOffer, in workspace: ViewerFileWorkspace, epoch: UInt64, run: ViewerFileRun) throws
    /// Runs or resumes a transfer that outlives its connection (DESK-4), blocking until it ends.
    func runFileJob(_ job: FileJob, epoch: UInt64, progress: FileJobProgress) -> FileJob.Outcome
    /// Ends a transfer that isn't running, on the desktop too while stream `epoch` is live.
    func cancelFileJob(_ job: FileJob, epoch: UInt64)
    func stop()
    /// The sole operation allowed to interrupt a blocking call on the worker.
    func cancel()
    func requestKeyframe()
    var grant: ViewerGrant? { get }
    var stopReason: String? { get }
    var reconnectable: Bool { get }
    var networkStats: ViewerNetworkStats? { get }
    /// Pictures shown and those that couldn't be decoded, 0 shown when unknown
    func reportPlayback(shown: Int, errors: Int)
    // Requirements, so a peer's own versions are the ones called through `any ViewerPeer`; the
    // extension below gives the defaults.
    func apps() throws -> [RemoteApp]
    func artwork(_ id: String) -> Data?
    func appSession(quit: String?) throws -> RemoteAppSession?
    func start(_ media: ViewerMedia, app: String, quality: ViewerQuality) throws -> ViewerFormat
    func gameSettings(_ app: String) -> GameSettings
    func setGameSettings(_ app: String, _ settings: GameSettings) throws
    func touchLayout(_ app: String) -> TouchLayout
    func setTouchLayout(_ app: String, _ layout: TouchLayout?) throws
    func start(_ media: ViewerMedia, ownMonitor size: (Int, Int), quality: ViewerQuality) throws -> ViewerFormat
    var resizesDisplay: Bool { get }
    /// DESK-8, for the next streams; one that can't have it fails to start.
    var supportsPrivacyScreen: Bool { get }
    /// The host types any text (DESK-11).
    var supportsText: Bool { get }
    /// The host takes a pen as a drawing tablet (DESK-12).
    var supportsPen: Bool { get }
    /// Input with no picture (DESK-14): `armInput` lets it through.
    func startTrackpad() throws
    func setPrivacyScreen(_ mode: PrivacyScreen)
    func setPacing(_ pacing: FramePacing)
    func resizeDisplay(_ size: (Int, Int)) throws -> ViewerFormat
    /// The host's clipboard as formatted text, a picture or text: nil when it has nothing to copy.
    func copyClipboard(epoch: UInt64) throws -> ClipContent?
    func sendClipboard(_ content: ClipContent, epoch: UInt64) throws
    // More than one viewer (DESK-6)
    /// Asks the viewer in control to let this device watch, and waits for its answer.
    func watch(_ media: ViewerMedia, quality: ViewerQuality, fullChroma: Bool) throws -> ViewerFormat
    /// Others can ask this device to watch only while it follows the room.
    func followViewers() throws -> ViewerRoom
    /// What to tell the person here while the PC is locked (DESK-13)
    var lockMessage: String? { get }
    var viewers: ViewerRoom? { get }
    func askControl() throws -> ViewerRoom
    func answer(_ id: UInt64, allow: Bool) throws -> ViewerRoom
    func giveControl(to id: UInt64) throws -> ViewerRoom
    func askToPlay() throws -> ViewerRoom
    func letPlay(_ id: UInt64, _ play: Bool) throws -> ViewerRoom
    /// GAME-10: this device's microphone on the PC. Record only while `microphone` is true.
    var supportsMicrophone: Bool { get }
    var microphone: Bool { get }
    func setMicrophone(_ on: Bool) throws
    func pushMicrophone(_ pcm: UnsafeBufferPointer<Float>)
    /// DESK-15: save the stream on this device, and whether the host shows it.
    var supportsRecordingNotice: Bool { get }
    func startRecording(_ url: URL) throws
    func stopRecording() -> RecordingStatus?
    var recordingStatus: RecordingStatus? { get }
    /// The watched stream's epoch and size now: it can go on under new keys without a call.
    func followStream() -> (epoch: UInt64, width: Int, height: Int)?
}

extension ViewerPeer {
    func reportPlayback(shown: Int, errors: Int) {}
    func watch(_ media: ViewerMedia, quality: ViewerQuality, fullChroma: Bool) throws -> ViewerFormat {
        throw CoreError("This viewer cannot watch another's stream.")
    }
    var lockMessage: String? { nil }
    func followViewers() throws -> ViewerRoom { throw CoreError("This viewer cannot see other viewers.") }
    var viewers: ViewerRoom? { nil }
    func askControl() throws -> ViewerRoom { throw CoreError("This viewer cannot ask for control.") }
    func answer(_ id: UInt64, allow: Bool) throws -> ViewerRoom { throw CoreError("This viewer cannot answer.") }
    func giveControl(to id: UInt64) throws -> ViewerRoom { throw CoreError("This viewer cannot give control.") }
    func askToPlay() throws -> ViewerRoom { throw CoreError("This viewer cannot ask to play.") }
    func letPlay(_ id: UInt64, _ play: Bool) throws -> ViewerRoom { throw CoreError("This viewer cannot say who plays.") }
    var supportsMicrophone: Bool { false }
    var microphone: Bool { false }
    func setMicrophone(_ on: Bool) throws { throw CoreError("This viewer has no microphone.") }
    func pushMicrophone(_ pcm: UnsafeBufferPointer<Float>) {}
    var supportsRecordingNotice: Bool { false }
    func startRecording(_ url: URL) throws { throw CoreError("This viewer cannot record.") }
    func stopRecording() -> RecordingStatus? { nil }
    var recordingStatus: RecordingStatus? { nil }
    func followStream() -> (epoch: UInt64, width: Int, height: Int)? { nil }
    func copyClipboard(epoch: UInt64) throws -> ClipContent? {
        throw CoreError("This viewer cannot copy pictures or formatted text.")
    }
    func sendClipboard(_ content: ClipContent, epoch: UInt64) throws {
        throw CoreError("This viewer cannot send pictures or formatted text.")
    }
    func start(_ media: ViewerMedia, ownMonitor size: (Int, Int), quality: ViewerQuality) throws -> ViewerFormat {
        throw CoreError("This viewer cannot give the desktop a monitor of its own.")
    }
    var resizesDisplay: Bool { false }
    var supportsPrivacyScreen: Bool { false }
    var supportsText: Bool { false }
    var supportsPen: Bool { false }
    func startTrackpad() throws { throw CoreError("This viewer has no trackpad.") }
    func setPrivacyScreen(_ mode: PrivacyScreen) {}
    func setPacing(_ pacing: FramePacing) {}
    func resizeDisplay(_ size: (Int, Int)) throws -> ViewerFormat {
        throw CoreError("This viewer cannot resize the host's monitor.")
    }
    /// The host's apps this device may start, without the plain desktop.
    func apps() throws -> [RemoteApp] { [] }
    /// An app's JPEG or PNG from the host itself, or nil.
    func artwork(_ id: String) -> Data? { nil }
    /// The game the host keeps running; with `quit`, quits that app first.
    func appSession(quit: String?) throws -> RemoteAppSession? { nil }
    func gameSettings(_ app: String) -> GameSettings { GameSettings() }
    func touchLayout(_ app: String) -> TouchLayout { TouchLayout() }
    func setTouchLayout(_ app: String, _ layout: TouchLayout?) throws {}
    func setGameSettings(_ app: String, _ settings: GameSettings) throws { throw CoreError("This viewer keeps no settings for games.") }
    /// A stream of one app from `apps()`, on a monitor of its own when the host can make one.
    func start(_ media: ViewerMedia, app: String, quality: ViewerQuality) throws -> ViewerFormat {
        throw CoreError("This viewer cannot start apps.")
    }
    func takeRumble() -> [ViewerRumble] { [] }
    func offeredFile(epoch: UInt64) throws -> ViewerFileOffer? { throw ViewerFileError.unavailable }
    func sendFile(at url: URL, epoch: UInt64, run: ViewerFileRun) throws { throw ViewerFileError.unavailable }
    func receiveFile(_ offer: ViewerFileOffer, in workspace: ViewerFileWorkspace, epoch: UInt64, run: ViewerFileRun) throws {
        throw ViewerFileError.unavailable
    }
    func runFileJob(_ job: FileJob, epoch: UInt64, progress: FileJobProgress) -> FileJob.Outcome {
        .failed(ViewerFileError.unavailable.localizedDescription)
    }
    func cancelFileJob(_ job: FileJob, epoch: UInt64) { job.cancel(nil, epoch: 0) }
}

struct ViewerBackend: Sendable {
    var connect: @Sendable (String, String?, String) throws -> (any ViewerPeer, ViewerWelcome)
    var makePIN: @Sendable () -> String
    var saved: @Sendable () throws -> [SavedViewerHost]
    var edit: @Sendable (String, String, String) throws -> Void
    var forget: @Sendable (String) throws -> Void
    var reset: @Sendable () throws -> Void
    /// Wakes a saved desktop; returns the other desktop that sent the packet, if one did.
    var wake: @Sendable (String, String) throws -> String? = { _, _ in nil }
    var testNetwork: @Sendable (String, String) throws -> NetworkTest = {
        try NetworkTest.run(directory: ViewerIdentity.directory().path, fingerprint: $0, name: $1).get()
    }

    static let live = Self(
        connect: { try NativeViewerPeer.connect(address: $0, expected: $1, name: $2) },
        makePIN: { CoreClient.take(sl_random_pin()) ?? "" },
        saved: {
            let json = CoreClient.take(sl_known_hosts_json(try ViewerIdentity.directory().path))
            return try decodeViewer([SavedViewerHost].self, json).sorted { ($0.last_used ?? 0) > ($1.last_used ?? 0) }
        },
        edit: { fingerprint, alias, address in
            guard sl_edit_host(try ViewerIdentity.directory().path, fingerprint, alias, address) else {
                throw CoreError("Could not update the saved desktop.")
            }
        },
        forget: { sl_forget_host(try ViewerIdentity.directory().path, $0) },
        reset: { try ViewerIdentity.reset() },
        wake: { fingerprint, name in
            var through: UnsafeMutablePointer<CChar>?
            let failure = CoreClient.take(sl_wake_host(try ViewerIdentity.directory().path, fingerprint, name, &through))
            let other = CoreClient.take(through)
            if let failure { throw CoreError(failure) }
            return other
        }
    )
}

enum ViewerIdentity {
    private static var location: URL {
        get throws {
            try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                        appropriateFor: nil, create: true)
                .appendingPathComponent("streetlight", isDirectory: true)
        }
    }

    static func directory() throws -> URL {
        var dir = try location
        let fm = FileManager.default
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)
        let protection: [FileAttributeKey: Any] = [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        try fm.setAttributes(protection, ofItemAtPath: dir.path)
        // Keep the existing bundle identity and path, but protect any legacy files on upgrade.
        for name in ["client.key.der", "client.crt.der", "hosts.json"] {
            let file = dir.appendingPathComponent(name)
            if fm.fileExists(atPath: file.path) { try fm.setAttributes(protection, ofItemAtPath: file.path) }
        }
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try dir.setResourceValues(values)
        return dir
    }

    static func reset() throws {
        let dir = try location
        if FileManager.default.fileExists(atPath: dir.path) { try FileManager.default.removeItem(at: dir) }
    }
}

private func decodeViewer<T: Decodable>(_ type: T.Type, _ json: String?) throws -> T {
    guard let json else { throw CoreError("The Streetlight core did not return session information.") }
    return try JSONDecoder().decode(type, from: Data(json.utf8))
}

// The handle is immutable. Pair/start/stop/free run on the session worker.
// Rust permits concurrent close, media feedback, and snapshots for a live handle.
private final class NativeViewerPeer: ViewerPeer, @unchecked Sendable {
    private let handle: OpaquePointer
    // Retained across sl_start until Rust has joined its media callbacks in sl_stop.
    private var media: ViewerMedia?

    private init(_ handle: OpaquePointer) { self.handle = handle }
    deinit {
        let context = media
        withExtendedLifetime(context) {
            sl_free(handle)
            context?.finish()
        }
    }

    static func connect(address: String, expected: String?, name: String) throws -> (NativeViewerPeer, ViewerWelcome) {
        let codecs = ViewerCodec.canDecodeHEVC ? #""H264","Hevc""# : #""H264""#
        let mode: ViewerPictureMode = ViewerPictureMode.canTryHighMotion ? .highMotion : .standard
        let caps = """
        {"codecs":[\(codecs)],"hdr":false,"max_width":\(mode.width),"max_height":\(mode.height),"max_fps":\(mode.fps),"cursor_metadata":true,"audio_channels":\(SpeakerLayout.channelsToAsk())}
        """
        let directory = try ViewerIdentity.directory().path
        var welcome: UnsafeMutablePointer<CChar>?
        var error: UnsafeMutablePointer<CChar>?
        var retryable = false
        guard let ptr = sl_connect_pinned_status(address, name, directory, caps, expected ?? "", &welcome, &error, &retryable) else {
            throw ViewerConnectFailure(message: CoreClient.take(error) ?? "Could not connect to the desktop.",
                                       retryable: retryable)
        }
        let peer = NativeViewerPeer(ptr)
        sl_disable_input(ptr)
        return (peer, try decodeViewer(ViewerWelcome.self, CoreClient.take(welcome)))
    }

    func pair(_ pin: String) throws -> Bool {
        var error: UnsafeMutablePointer<CChar>?
        let result = sl_pair(handle, pin, &error)
        if result < 0 { throw CoreError(CoreClient.take(error) ?? "Pairing failed.") }
        return result == 1
    }

    func displays() throws -> RemoteDisplayList {
        var error: UnsafeMutablePointer<CChar>?
        guard let reply = CoreClient.take(sl_displays_json(handle, &error)) else {
            throw CoreError(CoreClient.take(error) ?? "Could not read the desktop’s display list.")
        }
        return try decodeViewer(RemoteDisplayList.self, reply)
    }

    func apps() throws -> [RemoteApp] {
        var error: UnsafeMutablePointer<CChar>?
        guard let json = CoreClient.take(sl_apps_json(handle, &error)) else {
            throw CoreError(CoreClient.take(error) ?? "The host did not return its apps.")
        }
        return RemoteApp.launchable(json)
    }

    func artwork(_ id: String) -> Data? {
        var buffer = [UInt8](repeating: 0, count: Int(SL_MAX_APP_ARTWORK))
        var error: UnsafeMutablePointer<CChar>?
        let length = buffer.withUnsafeMutableBufferPointer { sl_app_artwork(handle, id, $0.baseAddress, $0.count, &error) }
        _ = CoreClient.take(error)
        return length > 0 ? Data(buffer[..<length]) : nil
    }

    /// This viewer's settings for one of the host's games (GAME-12)
    func gameSettings(_ app: String) -> GameSettings { GameSettings(json: CoreClient.take(sl_game_settings_json(handle, app))) }

    func setGameSettings(_ app: String, _ settings: GameSettings) throws {
        var error: UnsafeMutablePointer<CChar>?
        guard sl_set_game_settings(handle, app, settings.json, &error) else {
            throw CoreError(CoreClient.take(error) ?? "The settings could not be kept.")
        }
    }

    /// Where a game has its on-screen controls (GAME-6); nil puts the usual ones back.
    func touchLayout(_ app: String) -> TouchLayout { TouchLayout.parse(CoreClient.take(sl_touch_layout_json(handle, app))) ?? TouchLayout() }

    func setTouchLayout(_ app: String, _ layout: TouchLayout?) throws {
        var error: UnsafeMutablePointer<CChar>?
        guard sl_set_touch_layout(handle, app, layout?.json ?? "{}", &error) else {
            throw CoreError(CoreClient.take(error) ?? "The controls could not be kept.")
        }
    }

    func start(_ media: ViewerMedia, app: String, quality: ViewerQuality) throws -> ViewerFormat {
        try start(media, target: nil, quality: quality, app: app)
    }

    func appSession(quit: String?) throws -> RemoteAppSession? {
        var error: UnsafeMutablePointer<CChar>?
        guard let json = CoreClient.take(sl_app_session_json(handle, quit, &error)) else {
            throw CoreError(CoreClient.take(error) ?? "The host did not say which game is running.")
        }
        return RemoteAppSession.decode(json)
    }

    func start(_ media: ViewerMedia, target: RemoteDisplayTarget?, quality: ViewerQuality) throws -> ViewerFormat {
        try start(media, target: target, quality: quality, app: nil)
    }

    /// The desktop on a monitor of its own, `size` pixels.
    func start(_ media: ViewerMedia, ownMonitor size: (Int, Int), quality: ViewerQuality) throws -> ViewerFormat {
        try start(media, target: nil, quality: quality, app: nil, size: size)
    }

    var supportsPrivacyScreen: Bool { sl_supports_privacy_screen(handle) }
    var supportsText: Bool { sl_supports_text(handle) }
    var supportsPen: Bool { sl_supports_pen(handle) }
    func startTrackpad() throws {
        var error: UnsafeMutablePointer<CChar>?
        guard sl_start_input_only(handle, &error) else {
            throw CoreError(CoreClient.take(error) ?? "The desktop did not allow control.")
        }
    }
    func setPacing(_ pacing: FramePacing) { sl_set_smooth(handle, pacing == .smooth) }
    func setPrivacyScreen(_ mode: PrivacyScreen) { sl_set_privacy_screen(handle, mode.rawValue) }

    /// Whether the host can resize the stream's own monitor.
    var resizesDisplay: Bool { sl_supports_resize_display(handle) }

    /// Gives the stream's own monitor a new size, its windows staying on it. The media is
    /// configured again first; the old size comes back if the host couldn't give this one.
    func resizeDisplay(_ size: (Int, Int)) throws -> ViewerFormat {
        var error: UnsafeMutablePointer<CChar>?
        guard let json = CoreClient.take(sl_resize_display(handle, UInt32(size.0), UInt32(size.1), &error)) else {
            throw CoreError(CoreClient.take(error) ?? "The host could not resize its monitor.")
        }
        let format = try decodeViewer(ViewerFormat.self, json)
        media?.installEpoch(sl_session_epoch(handle))
        return format
    }

    func watch(_ media: ViewerMedia, quality: ViewerQuality, fullChroma: Bool) throws -> ViewerFormat {
        precondition(self.media == nil)
        var error: UnsafeMutablePointer<CChar>?
        let mode = media.pictureMode
        self.media = media
        // The host takes only the network settings: the picture is the stream's.
        let request = """
        {"display":{"width":\(mode.width),"height":\(mode.height),"fps":\(mode.fps),"scale":1,"virtual_display":false},
        "codec":"\(media.codec.rawValue)","color":"Sdr709","bitrate_kbps":\(quality.bitrate(for: mode)),"fec_percent":20,"max_shard_bytes":1200,"pace_mbps":\(UInt32.max),"app":null}
        """
        let ctx = Unmanaged.passUnretained(media).toOpaque()
        guard let json = CoreClient.take(sl_watch(handle, request, fullChroma, viewerConfigure, viewerVideo, viewerAudio, ctx, &error)) else {
            throw CoreError(CoreClient.take(error) ?? "The viewer in control didn't let this device watch.")
        }
        let format = try decodeViewer(ViewerFormat.self, json)
        media.installEpoch(sl_session_epoch(handle))
        return format
    }

    private func room(_ call: (UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>) -> UnsafeMutablePointer<CChar>?) throws -> ViewerRoom {
        var error: UnsafeMutablePointer<CChar>?
        guard let json = CoreClient.take(call(&error)) else { throw CoreError(CoreClient.take(error) ?? "The desktop didn't answer.") }
        return try decodeViewer(ViewerRoom.self, json)
    }
    var lockMessage: String? { CoreClient.take(sl_lock_message(handle)) }
    func followViewers() throws -> ViewerRoom { try room { sl_follow_viewers(handle, $0) } }
    var viewers: ViewerRoom? { CoreClient.take(sl_viewers_json(handle)).flatMap { try? decodeViewer(ViewerRoom.self, $0) } }
    func askControl() throws -> ViewerRoom { try room { sl_ask_control(handle, $0) } }
    func answer(_ id: UInt64, allow: Bool) throws -> ViewerRoom { try room { sl_answer_viewer(handle, id, allow, $0) } }
    func giveControl(to id: UInt64) throws -> ViewerRoom { try room { sl_give_control(handle, id, $0) } }
    func askToPlay() throws -> ViewerRoom { try room { sl_ask_to_play(handle, $0) } }
    func letPlay(_ id: UInt64, _ play: Bool) throws -> ViewerRoom { try room { sl_let_play(handle, id, play, $0) } }
    var supportsMicrophone: Bool { sl_supports_microphone(handle) }
    var microphone: Bool { sl_microphone(handle) }
    func setMicrophone(_ on: Bool) throws {
        var error: UnsafeMutablePointer<CChar>?
        guard sl_set_microphone(handle, on, &error) else { throw CoreError(CoreClient.take(error) ?? "The microphone could not be changed.") }
    }
    func pushMicrophone(_ pcm: UnsafeBufferPointer<Float>) { sl_push_microphone(handle, pcm.baseAddress, pcm.count) }
    var supportsRecordingNotice: Bool { sl_supports_recording_notice(handle) }
    func startRecording(_ url: URL) throws {
        var error: UnsafeMutablePointer<CChar>?
        guard sl_record_start(handle, url.path, &error) else { throw CoreError(CoreClient.take(error) ?? "Could not start recording.") }
    }
    func stopRecording() -> RecordingStatus? {
        CoreClient.take(sl_record_stop(handle)).flatMap { try? decodeViewer(RecordingStatus.self, $0) }
    }
    var recordingStatus: RecordingStatus? {
        CoreClient.take(sl_record_status(handle)).flatMap { try? decodeViewer(RecordingStatus.self, $0) }
    }
    func followStream() -> (epoch: UInt64, width: Int, height: Int)? {
        guard let media else { return nil }
        var width: UInt32 = 0, height: UInt32 = 0
        sl_stream_size(handle, &width, &height)
        let epoch = sl_session_epoch(handle)
        media.installEpoch(epoch)
        return (epoch, Int(width), Int(height))
    }

    private func start(_ media: ViewerMedia, target: RemoteDisplayTarget?, quality: ViewerQuality, app: String?,
                       size: (Int, Int)? = nil) throws -> ViewerFormat {
        precondition(self.media == nil)
        var error: UnsafeMutablePointer<CChar>?
        let mode = media.pictureMode
        let appJSON = try app.map { String(decoding: try JSONEncoder().encode($0), as: UTF8.self) } ?? "null"
        self.media = media
        let (width, height) = size ?? (mode.width, mode.height)
        let request = """
        {"display":{"width":\(width),"height":\(height),"fps":\(mode.fps),"scale":1,"virtual_display":\(app != nil || size != nil)},
        "codec":"\(media.codec.rawValue)","color":"Sdr709","bitrate_kbps":\(quality.bitrate(for: mode)),"fec_percent":20,"max_shard_bytes":1200,"pace_mbps":\(UInt32.max),"app":\(appJSON)}
        """
        let ctx = Unmanaged.passUnretained(media).toOpaque()
        let raw: UnsafeMutablePointer<CChar>?
        if let target {
            let selection = String(decoding: try JSONEncoder().encode(target), as: UTF8.self)
            raw = sl_start_display_configured(handle, request, selection, viewerConfigure, viewerVideo, viewerAudio, ctx, &error)
        } else {
            raw = sl_start_configured(handle, request, viewerConfigure, viewerVideo, viewerAudio, ctx, &error)
        }
        guard let json = CoreClient.take(raw) else {
            throw CoreError(CoreClient.take(error) ?? "Could not start the desktop stream.")
        }
        let format = try decodeViewer(ViewerFormat.self, json)
        media.installEpoch(sl_session_epoch(handle))
        return format
    }

    func stop() {
        if let media {
            sl_stop(handle)
            media.finish()
        }
        media = nil
    }
    func cancel() { sl_cancel(handle) }
    func requestKeyframe() { sl_request_idr(handle) }
    func setBitrate(_ kbps: UInt32) { sl_set_bitrate(handle, kbps) }
    func armInput() -> Bool { sl_enable_input(handle) }
    func pointer() -> HostPointer? { HostPointer(of: handle) }
    func pointerImage(_ id: UInt32) -> PointerImage? { PointerImage(id, of: handle) }
    func pauseInput() { sl_disable_input(handle) }

    func sendInput(_ event: ViewerInputEvent) {
        switch event {
        case let .key(code, down): sl_input_key(handle, code, down)
        case let .position(x, y): sl_input_mouse_abs(handle, x, y)
        case let .move(dx, dy): sl_input_mouse_move(handle, dx, dy)
        case let .button(number, down): sl_input_mouse_button(handle, number, down)
        case let .scroll(x, y): sl_input_scroll(handle, x, y)
        case let .touch(id, phase, x, y): sl_input_touch(handle, id, phase.rawValue, x, y)
        case let .gamepad(id, state):
            sl_input_gamepad(handle, id, state.buttons, state.lx, state.ly, state.rx, state.ry, state.lt, state.rt)
        case let .gamepadDisconnected(id): sl_input_gamepad_disconnected(handle, id)
        case let .touchPad(id, s):
            sl_input_touch_pad(handle, id, SLPadState(buttons: s.buttons, lx: s.lx, ly: s.ly, rx: s.rx, ry: s.ry, lt: s.lt, rt: s.rt))
        case let .text(old, new): sl_input_text(handle, old, new)
        case let .pen(pen):
            sl_input_pen(handle, pen.x, pen.y, pen.pressure, pen.tiltX, pen.tiltY,
                         (pen.near ? 1 : 0) | (pen.touching ? 2 : 0) | (pen.erasing ? 4 : 0))
        }
    }

    func takeRumble() -> [ViewerRumble] {
        var commands = [SLRumble](repeating: SLRumble(), count: 4)
        let count = sl_take_rumble(handle, &commands, commands.count)
        return commands.prefix(count).map {
            .init(id: $0.id, low: $0.low, high: $0.high, durationMs: $0.duration_ms)
        }
    }

    func clipboard(_ action: ViewerClipboardAction) throws -> String? {
        var error: UnsafeMutablePointer<CChar>?
        switch action {
        case .read:
            var text: UnsafeMutablePointer<CChar>?
            guard sl_clipboard_read(handle, &text, &error) else {
                throw CoreError(CoreClient.take(error) ?? "Could not copy desktop text.")
            }
            return CoreClient.take(text)
        case .write(let text):
            let ok = Array(text.utf8).withUnsafeBufferPointer {
                sl_clipboard_write(handle, $0.baseAddress, $0.count, &error)
            }
            guard ok else { throw CoreError(CoreClient.take(error) ?? "Could not send text to the desktop.") }
            return nil
        }
    }

    func copyClipboard(epoch: UInt64) throws -> ClipContent? {
        try ClipContent.read(handle, epoch: epoch)
    }

    func sendClipboard(_ content: ClipContent, epoch: UInt64) throws {
        try content.send(handle, epoch: epoch)
    }

    func chat(_ action: ViewerChatAction, epoch: UInt64) throws -> ViewerChatReply {
        let encoded = String(decoding: try JSONEncoder().encode(action), as: UTF8.self)
        var error: UnsafeMutablePointer<CChar>?
        guard let reply = CoreClient.take(sl_chat_json(handle, epoch, encoded, &error)) else {
            throw CoreError(CoreClient.take(error) ?? "Chat exchange failed.")
        }
        return try decodeViewer(ViewerChatReply.self, reply)
    }

    func offeredFile(epoch: UInt64) throws -> ViewerFileOffer? {
        var error: UnsafeMutablePointer<CChar>?
        guard let json = CoreClient.take(sl_file_offered_json(handle, epoch, &error)) else {
            throw ViewerFileError(core: CoreClient.take(error))
        }
        return try ViewerFileOffer.read(json)
    }

    func runFileJob(_ job: FileJob, epoch: UInt64, progress: FileJobProgress) -> FileJob.Outcome {
        job.run(handle, epoch: epoch, progress: progress)
    }

    func cancelFileJob(_ job: FileJob, epoch: UInt64) { job.cancel(handle, epoch: epoch) }

    func sendFile(at url: URL, epoch: UInt64, run: ViewerFileRun) throws {
        var error: UnsafeMutablePointer<CChar>?
        let context = Unmanaged.passUnretained(run).toOpaque()
        let sent = withExtendedLifetime(run) { sl_file_send(handle, epoch, url.path, viewerFileProgress, context, &error) }
        if !sent { throw ViewerFileError(core: CoreClient.take(error)) }
    }

    func receiveFile(_ offer: ViewerFileOffer, in workspace: ViewerFileWorkspace, epoch: UInt64, run: ViewerFileRun) throws {
        var error: UnsafeMutablePointer<CChar>?
        let context = Unmanaged.passUnretained(run).toOpaque()
        let received = withExtendedLifetime(run) {
            sl_file_receive(handle, epoch, offer.json, workspace.directory.path, viewerFileProgress, context, &error)
        }
        if !received { throw ViewerFileError(core: CoreClient.take(error)) }
    }
    var grant: ViewerGrant? { try? decodeViewer(ViewerGrant.self, CoreClient.take(sl_permissions_json(handle))) }
    var stopReason: String? { CoreClient.take(sl_stopped_reason(handle)) }
    var reconnectable: Bool { sl_reconnectable(handle) }
    func reportPlayback(shown: Int, errors: Int) { sl_report_playback(handle, UInt64(max(0, shown)), UInt64(max(0, errors))) }
    var networkStats: ViewerNetworkStats? { try? decodeViewer(ViewerNetworkStats.self, CoreClient.take(sl_stats_json(handle))) }
}

private let viewerConfigure: sl_configure_cb = { context, json in
    guard let context, let json,
          let format = try? decodeViewer(ViewerFormat.self, String(cString: json)) else { return false }
    let media = Unmanaged<ViewerMedia>.fromOpaque(context).takeUnretainedValue()
    return media.configure(format)
}

private let viewerVideo: sl_video_cb = { context, bytes, count, frame, key, wait in
    guard let context, let bytes else { return }
    Unmanaged<ViewerMedia>.fromOpaque(context).takeUnretainedValue()
        .submit(UnsafeBufferPointer(start: bytes, count: count), frame: frame, key: key, wait: wait)
}

private let viewerAudio: sl_audio_cb = { context, bytes, count in
    guard let context, let bytes else { return }
    Unmanaged<ViewerMedia>.fromOpaque(context).takeUnretainedValue().audio
        .push(UnsafeBufferPointer(start: bytes, count: count))
}
