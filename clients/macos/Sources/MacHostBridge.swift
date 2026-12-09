import AppKit
import ScreenCaptureKit
import StreetlightHost

struct HostFormat: Decodable {
    let width, height, fps: Int
    let codec: Codec
    let audio: Bool
    let displays: [String]
    var label: String { "\(width) × \(height) · \(fps) Hz · \(codec.label)" }
}

struct HostStatus: Decodable {
    struct PairPrompt: Decodable, Equatable {
        let owner: UInt64
        let client_name, fingerprint: String
    }
    struct Device: Decodable, Identifiable {
        var id: String { fingerprint }
        let name, fingerprint: String
        let permissions: AccessFlags
    }
    let port: UInt16
    let pending: PairPrompt?
    let client: String?
    let format: HostFormat?
    let audio_packets, video_frames: UInt64
    let access: AccessFlags?
    let clipboard_available: Bool?
    let chat_room: String?
    let files_available: Bool?
    let files_room: String?
    let devices: [Device]
}

struct MacDisplay: Identifiable {
    let id: CGDirectDisplayID
    let name: String
    let bounds: CGRect
    let rotation: Int
    let pixelWidth: Int
    let pixelHeight: Int

    init(id: CGDirectDisplayID, name: String) {
        self.id = id
        self.name = name
        bounds = CGDisplayBounds(id)
        rotation = Int(CGDisplayRotation(id).rounded())
        let mode = CGDisplayCopyDisplayMode(id)
        let width = mode?.pixelWidth ?? CGDisplayPixelsWide(id)
        let height = mode?.pixelHeight ?? CGDisplayPixelsHigh(id)
        let rotate = (Double(width) / Double(max(1, height)) > 1) != (bounds.width > bounds.height)
        (pixelWidth, pixelHeight) = rotate ? (height, width) : (width, height)
    }

    var descriptionForViewer: [String: Any] {
        ["id": String(id), "name": name, "x": Int(bounds.minX), "y": Int(bounds.minY),
         "width": Int(bounds.width), "height": Int(bounds.height),
         "pixel_width": pixelWidth, "pixel_height": pixelHeight, "rotation": (rotation % 360 + 360) % 360]
    }
}

final class MacHostBridge: @unchecked Sendable {
    enum Source {
        case displays([MacDisplay]), synthetic
        #if STREETLIGHT_VIEWER_CHECKS
        case labWindow(CGWindowID)
        #endif
    }

    private let source: Source
    private let lock = NSLock()
    private var handle: OpaquePointer?
    private var capture: HostCapture?
    private var input: MacHostInput?
    private var inputAllowed = false
    private var administrativeUI = false
    private var localFilePanel = false
    private var failure: String?
    private var enabled = true

    init(source: Source) { self.source = source }

    func open(name: String, audio: Bool, hevc: Bool, port: UInt16 = 47800, mediaPort: UInt16 = 47801,
              directory: URL, labFiles: Bool = false, loopbackOnly: Bool = false, loopbackIPv6: Bool = false) throws {
        let width: Int, height: Int
        let displays: [[String: Any]]
        switch source {
        case let .displays(allowed):
            guard let first = allowed.first else { throw ViewerError("No displays are available to share.") }
            (width, height) = (Int(first.bounds.width), Int(first.bounds.height))
            displays = allowed.map(\.descriptionForViewer)
        case .synthetic:
            (width, height) = (1920, 1080)
            displays = [["id": "fixture", "name": "Test Display", "x": 0, "y": 0, "width": width,
                         "height": height, "pixel_width": width, "pixel_height": height, "rotation": 0]]
        #if STREETLIGHT_VIEWER_CHECKS
        case .labWindow:
            (width, height) = (1280, 720)
            displays = [["id": "fixture", "name": "Streetlight Capture Lab", "x": 0, "y": 0, "width": width,
                         "height": height, "pixel_width": width, "pixel_height": height, "rotation": 0]]
        #endif
        }
        let fileSupport: Bool
        if case .displays = source { fileSupport = true } else { fileSupport = labFiles }
        let json: [String: Any] = ["name": name, "data_dir": directory.path, "width": width,
            "height": height, "displays": displays, "audio": audio, "hevc": hevc, "control": lock.withLock { inputAllowed },
            "files": fileSupport, "loopback_only": labFiles || loopbackOnly, "loopback_ipv6": loopbackIPv6,
            "control_port": port, "media_port": mediaPort]
        let text = String(decoding: try JSONSerialization.data(withJSONObject: json), as: UTF8.self)
        var error: UnsafeMutablePointer<CChar>?
        let ctx = Unmanaged.passUnretained(self).toOpaque()
        // Synthetic hosts have no access to the signed-in user's pasteboard.
        let clipboard: sl_host_clipboard_cb?
        if case .displays = source { clipboard = receiveHostClipboard }
        else { clipboard = nil }
        guard let handle = sl_host_open_with_clipboard(text, ctx, startHostCapture, stopHostCapture,
                                                       receiveHostInput, clipboard, &error) else {
            throw ViewerError(Self.take(error) ?? "Could not start the host.")
        }
        lock.withLock { self.handle = handle }
    }

    /// Called on the UI first to revoke input and output, before doing blocking shutdown.
    func disable() {
        lock.withLock {
            enabled = false
            inputAllowed = false
            input?.releaseAll()
        }
    }

    func close() {
        disable()
        let h = lock.withLock {
            let h = handle
            handle = nil
            return h
        }
        if let h { sl_host_free(h) }
    }

    func status() -> HostStatus? {
        let string = lock.withLock { handle.flatMap { Self.take(sl_host_status($0)) } }
        return try? CorePeer.decode(HostStatus.self, string)
    }

    var healthFailure: String? { lock.withLock { failure } }

    func report(_ issue: String, for epoch: UInt64) {
        lock.withLock {
            guard capture?.epoch == epoch else { return }
            failure = issue
            enabled = false
            inputAllowed = false
            input?.releaseAll()
        }
    }

    func respond(_ owner: UInt64, pin: String?, remember: Bool = true, guestChat: Bool = false) -> Bool {
        lock.withLock {
            guard enabled, let handle else { return false }
            if let pin { return sl_host_respond_with_chat(handle, owner, pin, remember, guestChat) }
            return sl_host_respond_with_chat(handle, owner, nil, remember, false)
        }
    }

    func chat(room: String, action: Any) -> HostChatReply? {
        guard let bytes = try? JSONSerialization.data(withJSONObject: ["room": room, "action": action]) else { return nil }
        let request = String(decoding: bytes, as: UTF8.self)
        let response = lock.withLock { () -> String? in
            guard enabled, let handle else { return nil }
            return Self.take(sl_host_local_chat(handle, request))
        }
        return try? CorePeer.decode(HostChatReply.self, response)
    }

    func files(room: String) -> HostFileSession? {
        lock.withLock {
            guard enabled, let handle, let scope = sl_host_files(handle, room) else { return nil }
            return HostFileSession(scope)
        }
    }

    func setAdministrativeUI(_ visible: Bool) {
        lock.withLock {
            if visible && !administrativeUI { input?.releaseAll() }
            administrativeUI = visible
        }
    }

    func setFilePanel(_ visible: Bool) {
        lock.withLock {
            if visible && !localFilePanel { input?.releaseAll() }
            localFilePanel = visible
        }
    }

    func setInputAllowed(_ value: Bool) {
        lock.withLock {
            inputAllowed = value && enabled
            if !inputAllowed { input?.releaseAll() }
            if let handle { sl_host_enable_input(handle, inputAllowed) }
        }
    }

    func setPolicy(_ fingerprint: String, rules: AccessFlags?) -> Bool {
        lock.withLock {
            guard let handle else { return false }
            if let rules {
                guard let bytes = try? JSONEncoder().encode(rules) else { return false }
                return sl_host_device_policy(handle, fingerprint, String(decoding: bytes, as: UTF8.self))
            }
            return sl_host_device_policy(handle, fingerprint, nil)
        }
    }

    func disconnectViewer() { lock.withLock { if let handle { sl_host_disconnect_viewer(handle) } } }

    func exchangeClipboard(epoch: UInt64, outbound: String?) -> HostClipboardResult {
        guard lock.withLock({
            enabled && handle.map { sl_host_clipboard_allowed($0, epoch, outbound != nil) } == true
        }) else { return .denied }
        return HostClipboardResult.exchange(outbound, pasteboard: .general)
    }

    fileprivate func start(epoch: UInt64, format: HostFormat) -> Bool {
        let selected: Source
        switch source {
        case let .displays(allowed):
            let screens = allowed.filter { format.displays.contains(String($0.id)) }
            guard !screens.isEmpty && screens.count == format.displays.count else { return false }
            selected = .displays(screens)
        case .synthetic: selected = .synthetic
        #if STREETLIGHT_VIEWER_CHECKS
        case .labWindow: selected = source
        #endif
        }
        let capture = HostCapture(bridge: self, source: selected, epoch: epoch, format: format)
        let accepted = lock.withLock {
            guard enabled, self.capture == nil else { return false }
            self.capture = capture
            if case let .displays(screens) = selected { input = MacHostInput(screens) }
            return true
        }
        guard accepted else { return false }
        let reply = StartupReply()
        let task = Task.detached {
            do { try await capture.start(); reply.finish(.success(())) }
            catch { reply.finish(.failure(error)) }
        }
        if reply.ready.wait(timeout: .now() + 9) != .success {
            task.cancel()
            capture.stop()
            report("Screen capture did not start in time.", for: epoch)
            return false
        }
        if let issue = reply.failure {
            capture.stop()
            report(issue, for: epoch)
            return false
        }
        return lock.withLock { enabled && self.capture === capture }
    }

    fileprivate func stop(epoch: UInt64) {
        let old = lock.withLock { () -> HostCapture? in
            guard capture?.epoch == epoch else { return nil }
            let old = capture
            capture = nil
            input?.releaseAll()
            input = nil
            return old
        }
        old?.stop()
    }

    fileprivate func event(epoch: UInt64, kind: UInt32, a: Int32, b: Int32) {
        lock.withLock {
            guard enabled, inputAllowed, !administrativeUI, !localFilePanel, capture?.epoch == epoch else { return }
            guard MacPermissions.canControl else { inputAllowed = false; input?.releaseAll(); return }
            input?.deliver(kind, a, b)
        }
    }

    func controls(_ epoch: UInt64) -> (bitrate: UInt32, force: Bool)? {
        lock.withLock {
            guard enabled, let handle, capture?.epoch == epoch else { return nil }
            var rate: UInt32 = 0
            let force = sl_host_video_controls(handle, epoch, &rate)
            return rate == 0 ? nil : (rate, force)
        }
    }

    func forceKeyframe(_ epoch: UInt64) {
        lock.withLock { if let handle, enabled { sl_host_force_idr(handle, epoch) } }
    }

    func send(_ bytes: Data, epoch: UInt64, keyframe: Bool, time: UInt32) {
        lock.withLock {
            guard enabled, let handle else { return }
            bytes.withUnsafeBytes {
                if let p = $0.bindMemory(to: UInt8.self).baseAddress { sl_host_video(handle, epoch, p, $0.count, keyframe, time) }
            }
        }
    }

    func send(_ pcm: [Float], epoch: UInt64) {
        lock.withLock {
            guard enabled, let handle else { return }
            pcm.withUnsafeBufferPointer { if let p = $0.baseAddress { sl_host_pcm(handle, epoch, p, $0.count) } }
        }
    }

    private static func take(_ p: UnsafeMutablePointer<CChar>?) -> String? {
        guard let p else { return nil }
        defer { sl_host_string_free(p) }
        return String(cString: p)
    }
}

private final class StartupReply: @unchecked Sendable {
    let ready = DispatchSemaphore(value: 0)
    private let lock = NSLock()
    private var issue: String?
    var failure: String? { lock.withLock { issue } }
    func finish(_ value: Result<Void, Error>) {
        if case let .failure(error) = value { lock.withLock { issue = error.localizedDescription } }
        ready.signal()
    }
}

private let startHostCapture: sl_host_start_cb = { ctx, epoch, json in
    guard let ctx, let json, let format = try? CorePeer.decode(HostFormat.self, String(cString: json)) else { return false }
    return Unmanaged<MacHostBridge>.fromOpaque(ctx).takeUnretainedValue().start(epoch: epoch, format: format)
}
private let stopHostCapture: sl_host_stop_cb = { ctx, epoch in
    if let ctx { Unmanaged<MacHostBridge>.fromOpaque(ctx).takeUnretainedValue().stop(epoch: epoch) }
}
private let receiveHostInput: sl_host_input_cb = { ctx, epoch, kind, a, b in
    if let ctx { Unmanaged<MacHostBridge>.fromOpaque(ctx).takeUnretainedValue().event(epoch: epoch, kind: kind, a: a, b: b) }
}
