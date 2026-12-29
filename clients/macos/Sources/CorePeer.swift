import AppKit
import Foundation
import StreetlightCore

struct HostWelcome: Decodable {
    let host_name, host_fingerprint, host_addr: String
    let paired: Bool
    let capabilities: DesktopCapabilities?
}

struct DesktopCapabilities: Decodable {
    let codecs: [String]
    let mirror, virtual_display, keyboard_mouse, audio: Bool
    let extensions: [UInt16]
    var displaySelection: Bool { extensions.contains(1) }
    var textClipboard: Bool { extensions.contains(2) }
    /// Formatted text and pictures too (DESK-3)
    var richClipboard: Bool { extensions.contains(9) }
    /// H.264 4:4:4 from the host's CPU, for Sharp text (DESK-5)
    var fullChroma: Bool { extensions.contains(8) }
    /// More than one viewer: others can ask to watch, and control moves between them (DESK-6).
    var multiViewer: Bool { extensions.contains(24) }
    var sessionChat: Bool { extensions.contains(3) }
    var fileTransfer: Bool { extensions.contains(4) }
    var appSessions: Bool { extensions.contains(21) }
    /// Monitors made to match this Mac's screens (DESK-7)
    var displayLayout: Bool { virtual_display && extensions.contains(6) }
}

struct AccessFlags: Codable, Equatable {
    var view, control, audio: Bool
    var clipboardRead = false
    var clipboardWrite = false
    var chat = false
    var fileSend = false
    var fileReceive = false

    enum CodingKeys: String, CodingKey {
        case view, control, audio, chat
        case clipboardRead = "clipboard_read"
        case clipboardWrite = "clipboard_write"
        case fileSend = "file_send"
        case fileReceive = "file_receive"
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        view = try values.decode(Bool.self, forKey: .view)
        control = try values.decode(Bool.self, forKey: .control)
        audio = try values.decode(Bool.self, forKey: .audio)
        clipboardRead = try values.decodeIfPresent(Bool.self, forKey: .clipboardRead) ?? false
        clipboardWrite = try values.decodeIfPresent(Bool.self, forKey: .clipboardWrite) ?? false
        chat = try values.decodeIfPresent(Bool.self, forKey: .chat) ?? false
        fileSend = try values.decodeIfPresent(Bool.self, forKey: .fileSend) ?? false
        fileReceive = try values.decodeIfPresent(Bool.self, forKey: .fileReceive) ?? false
    }
}

struct HostEntry: Identifiable, Equatable {
    var id: String { fingerprint ?? address }
    let name, address: String
    let fingerprint: String?
    var online: Bool
    var lastUsed: UInt64 = 0
    /// It has said how to wake it (REACH-1).
    var wakes = false
}

private struct SavedHost: Decodable {
    let name, last_addr, fingerprint: String
    let display_name, preferred_addr: String?
    let last_used: UInt64?
    let wake_targets: [WakeAddress]?
    struct WakeAddress: Decodable {}
}
private struct DiscoveredHost: Decodable { let name, addr: String }

struct LinkStats: Decodable {
    var fps: Double = 0
    var rtt_ms: Double = 0
    var frames_lost: UInt64 = 0
    var frames_recovered: UInt64 = 0
    var idr_requests: UInt64 = 0
    var keyframes: UInt64 = 0
    var health = StreamHealth()
}

protocol InputPeer: AnyObject {
    func key(_ code: UInt16, _ down: Bool)
    func point(_ x: UInt16, _ y: UInt16)
    /// Relative motion, for a game that took the mouse
    func moveBy(_ dx: Int32, _ dy: Int32)
    func button(_ number: UInt8, _ down: Bool)
    func scroll(_ x: Int32, _ y: Int32)
}

final class CorePeer: InputPeer, ControllerPeer, PointerSource, @unchecked Sendable {
    private let handle: OpaquePointer
    private init(_ handle: OpaquePointer) { self.handle = handle }
    deinit { sl_free(handle) }

    static var dataDirectory: String {
        let directory = ProcessInfo.processInfo.environment["STREETLIGHT_DATA_DIR"].map {
            URL(fileURLWithPath: $0, isDirectory: true)
        } ?? FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Streetlight", isDirectory: true)
        return directory.path
    }

    static func connect(_ address: String, codecs: [Codec] = [.h264, .hevc], expected: String? = nil) throws -> (CorePeer, HostWelcome) {
        let caps: [String: Any] = ["codecs": codecs.map(\.rawValue), "hdr": false, "max_width": 3840,
                                  "max_height": 2160, "max_fps": 120, "audio_channels": SpeakerLayout.channelsToAsk(),
                                  "cursor_metadata": true]
        let json = String(decoding: try JSONSerialization.data(withJSONObject: caps), as: UTF8.self)
        let name = Host.current().localizedName ?? "Streetlight for Mac"
        var welcome: UnsafeMutablePointer<CChar>?, err: UnsafeMutablePointer<CChar>?
        guard let handle = sl_connect_pinned(address, name, dataDirectory, json, expected ?? "", &welcome, &err) else {
            throw ViewerError(take(err) ?? "Could not connect to the host.")
        }
        let peer = CorePeer(handle)
        let value = try decode(HostWelcome.self, take(welcome))
        return (peer, value)
    }

    func pair(pin: String) throws {
        var err: UnsafeMutablePointer<CChar>?
        let result = sl_pair(handle, pin, &err)
        guard result == 1 else {
            throw ViewerError(result < 0 ? Self.take(err) ?? "Pairing failed." : "The PIN did not match, or the host declined pairing.")
        }
    }

    func displays() throws -> RemoteDisplayList {
        var err: UnsafeMutablePointer<CChar>?
        guard let json = Self.take(sl_displays_json(handle, &err)) else {
            throw ViewerError(Self.take(err) ?? "The host did not return a display list.")
        }
        return try Self.decode(RemoteDisplayList.self, json)
    }

    /// The apps this Mac may start on the host, without the plain desktop.
    func apps() throws -> [RemoteApp] {
        var err: UnsafeMutablePointer<CChar>?
        guard let json = Self.take(sl_apps_json(handle, &err)) else {
            throw ViewerError(Self.take(err) ?? "The host did not return its apps.")
        }
        return RemoteApp.launchable(json)
    }

    /// The game the host keeps running; with `quit`, quits that app first. Stop this Mac's own
    /// stream of it before quitting.
    func appSession(quit: String? = nil) throws -> RemoteAppSession? {
        var err: UnsafeMutablePointer<CChar>?
        guard let json = Self.take(sl_app_session_json(handle, quit, &err)) else {
            throw ViewerError(Self.take(err) ?? "The host did not say which game is running.")
        }
        return RemoteAppSession.decode(json)
    }

    /// An app's JPEG or PNG from the host, or nil when it has none or doesn't send pictures.
    func artwork(_ id: String) -> Data? {
        var buffer = [UInt8](repeating: 0, count: Int(SL_MAX_APP_ARTWORK))
        var err: UnsafeMutablePointer<CChar>?
        let length = buffer.withUnsafeMutableBufferPointer { sl_app_artwork(handle, id, $0.baseAddress, $0.count, &err) }
        _ = Self.take(err)
        return length > 0 ? Data(buffer[..<length]) : nil
    }

    /// This viewer's settings for one of the host's games (GAME-12)
    func gameSettings(_ app: String) -> GameSettings { GameSettings(json: Self.take(sl_game_settings_json(handle, app))) }

    func setGameSettings(_ app: String, _ settings: GameSettings) throws {
        var error: UnsafeMutablePointer<CChar>?
        guard sl_set_game_settings(handle, app, settings.json, &error) else {
            throw ViewerError(Self.take(error) ?? "The settings could not be kept.")
        }
    }

    /// DESK-8, for the next streams; one that can't have it fails to start.
    func setPacing(_ pacing: FramePacing) { sl_set_smooth(handle, pacing == .smooth) }

    func setPrivacyScreen(_ mode: PrivacyScreen) { sl_set_privacy_screen(handle, mode.rawValue) }

    func start(_ request: StreamRequest, media: DesktopMedia, target: RemoteDisplayTarget? = nil) throws -> StreamInfo {
        let json = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
        var err: UnsafeMutablePointer<CChar>?
        let opaque = Unmanaged.passUnretained(media).toOpaque()
        let reply: UnsafeMutablePointer<CChar>?
        if let target {
            let selection = String(decoding: try JSONEncoder().encode(target), as: UTF8.self)
            reply = sl_start_display_configured(handle, json, selection, configureMedia, receiveVideo, receiveAudio, opaque, &err)
        } else {
            reply = sl_start_configured(handle, json, configureMedia, receiveVideo, receiveAudio, opaque, &err)
        }
        guard let info = Self.take(reply) else {
            throw ViewerError(Self.take(err) ?? "The stream could not start.")
        }
        return try Self.decode(StreamInfo.self, info)
    }

    /// nil when the host's clipboard has no plain text.
    func copyHostText() throws -> String? {
        var text: UnsafeMutablePointer<CChar>?, err: UnsafeMutablePointer<CChar>?
        guard sl_clipboard_read(handle, &text, &err) else {
            throw ViewerError(Self.take(err) ?? "Could not copy the host's text.")
        }
        return Self.take(text)
    }

    /// The host's clipboard as formatted text, a picture or text: nil when it has nothing to copy.
    func copyHostClipboard(epoch: UInt64) throws -> ClipContent? {
        try ClipContent.read(handle, epoch: epoch)
    }

    func sendClipboard(_ content: ClipContent, epoch: UInt64) throws {
        try content.send(handle, epoch: epoch)
    }

    func sendText(_ text: String) throws {
        var err: UnsafeMutablePointer<CChar>?
        let sent = Array(text.utf8).withUnsafeBufferPointer { sl_clipboard_write(handle, $0.baseAddress, $0.count, &err) }
        guard sent else { throw ViewerError(Self.take(err) ?? "Could not send the text to the host.") }
    }

    /// Bound to the epoch of the stream it was asked for: it fails rather than reach a later one.
    func chat(_ action: ViewerChatAction, epoch: UInt64) throws -> ViewerChatReply {
        let encoded = String(decoding: try JSONEncoder().encode(action), as: UTF8.self)
        var err: UnsafeMutablePointer<CChar>?
        guard let reply = Self.take(sl_chat_json(handle, epoch, encoded, &err)) else {
            throw ViewerError(Self.take(err) ?? "The chat exchange failed.")
        }
        return try Self.decode(ViewerChatReply.self, reply)
    }

    var sessionEpoch: UInt64 { sl_session_epoch(handle) }
    /// The host's offered file as JSON, or nil when it offers none.
    func offeredFile(epoch: UInt64) throws -> String? { try FileJob.offered(handle, epoch: epoch) }
    func run(_ job: FileJob, epoch: UInt64, progress: FileJobProgress) -> FileJob.Outcome {
        job.run(handle, epoch: epoch, progress: progress)
    }
    func cancel(_ job: FileJob, epoch: UInt64) { job.cancel(handle, epoch: epoch) }

    /// Whether the host can give this stream's own monitor a new size.
    var resizesDisplay: Bool { sl_supports_resize_display(handle) }

    /// Gives the stream's own monitor a new size in pixels, its windows staying on it. The media's
    /// `configure` runs again first. The old size comes back if the host couldn't give this one.
    func resizeDisplay(width: Int, height: Int) throws -> StreamInfo {
        var err: UnsafeMutablePointer<CChar>?
        guard let info = Self.take(sl_resize_display(handle, UInt32(width), UInt32(height), &err)) else {
            throw ViewerError(Self.take(err) ?? "The host could not resize its monitor.")
        }
        return try Self.decode(StreamInfo.self, info)
    }

    /// Asks the viewer in control to let this Mac watch, and waits for its answer (up to a
    /// minute). When the stream goes on under new keys, `configure` runs again on a worker thread.
    func watch(_ request: StreamRequest, fullChroma: Bool, media: DesktopMedia) throws -> StreamInfo {
        let json = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
        var err: UnsafeMutablePointer<CChar>?
        let opaque = Unmanaged.passUnretained(media).toOpaque()
        guard let info = Self.take(sl_watch(handle, json, fullChroma, configureMedia, receiveVideo, receiveAudio, opaque, &err)) else {
            throw ViewerError(Self.take(err) ?? "The viewer in control didn't let this Mac watch.")
        }
        return try Self.decode(StreamInfo.self, info)
    }

    private func room(_ call: (UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>) -> UnsafeMutablePointer<CChar>?) throws -> ViewerRoom {
        var err: UnsafeMutablePointer<CChar>?
        guard let json = Self.take(call(&err)) else { throw ViewerError(Self.take(err) ?? "The host didn't answer.") }
        return try Self.decode(ViewerRoom.self, json)
    }
    /// Others can ask this Mac to watch only while it follows the room.
    func followViewers() throws -> ViewerRoom { try room { sl_follow_viewers(handle, $0) } }
    func askControl() throws -> ViewerRoom { try room { sl_ask_control(handle, $0) } }
    func answer(_ id: UInt64, allow: Bool) throws -> ViewerRoom { try room { sl_answer_viewer(handle, id, allow, $0) } }
    func askToPlay() throws -> ViewerRoom { try room { sl_ask_to_play(handle, $0) } }
    func letPlay(_ id: UInt64, _ play: Bool) throws -> ViewerRoom { try room { sl_let_play(handle, id, play, $0) } }
    func giveControl(to id: UInt64) throws -> ViewerRoom { try room { sl_give_control(handle, id, $0) } }
    /// What to tell the person here while the PC is locked (DESK-13)
    var lockMessage: String? { Self.take(sl_lock_message(handle)) }
    /// The room as the host last said
    var viewers: ViewerRoom? { Self.take(sl_viewers_json(handle)).flatMap { try? Self.decode(ViewerRoom.self, $0) } }
    /// The size of the stream being received, which changes when a watched stream goes on at another
    var streamSize: (Int, Int) {
        var width: UInt32 = 0, height: UInt32 = 0
        sl_stream_size(handle, &width, &height)
        return (Int(width), Int(height))
    }

    func close() { sl_cancel(handle) }
    func stop() { sl_stop(handle) }
    func setBitrate(_ kbps: UInt32) { sl_set_bitrate(handle, kbps) }
    func refreshPicture() { sl_request_idr(handle) }
    func key(_ code: UInt16, _ down: Bool) { sl_input_key(handle, code, down) }
    func point(_ x: UInt16, _ y: UInt16) { sl_input_mouse_abs(handle, x, y) }
    func moveBy(_ dx: Int32, _ dy: Int32) { sl_input_mouse_move(handle, dx, dy) }

    func pointer() -> HostPointer? { HostPointer(of: handle) }
    func pointerImage(_ id: UInt32) -> PointerImage? { PointerImage(id, of: handle) }
    func button(_ number: UInt8, _ down: Bool) { sl_input_mouse_button(handle, number, down) }
    func scroll(_ x: Int32, _ y: Int32) { sl_input_scroll(handle, x, y) }

    var presentsDualSense: Bool { sl_presents_dualsense(handle) }
    func padState(_ kind: ControllerKind, _ id: UInt8, _ s: ControllerState) {
        if kind == .xbox && !presentsDualSense {
            sl_input_gamepad(handle, id, s.buttons, s.lx, s.ly, s.rx, s.ry, s.lt, s.rt)
        } else {
            sl_input_pad_state(handle, kind.rawValue, id, s.buttons, s.lx, s.ly, s.rx, s.ry, s.lt, s.rt)
        }
    }
    func padMotion(_ id: UInt8, timestampUs: UInt32, gyro: SIMD3<Float>, accel: SIMD3<Float>) {
        sl_input_pad_motion(handle, id, timestampUs, gyro.x, gyro.y, gyro.z, accel.x, accel.y, accel.z)
    }
    func padTouchpad(_ id: UInt8, _ first: SIMD2<UInt16>?, _ second: SIMD2<UInt16>?) {
        sl_input_pad_touchpad(handle, id, first != nil, first?.x ?? 0, first?.y ?? 0, second != nil, second?.x ?? 0, second?.y ?? 0)
    }
    func padBattery(_ id: UInt8, percent: UInt8, charging: Bool) { sl_input_pad_battery(handle, id, percent, charging) }
    func padDisconnected(_ id: UInt8) { sl_input_gamepad_disconnected(handle, id) }
    func takeRumble() -> [ControllerRumble] {
        var commands = [SLRumble](repeating: SLRumble(), count: 4)
        let count = sl_take_rumble(handle, &commands, commands.count)
        return commands.prefix(count).map { ControllerRumble(id: $0.id, low: $0.low, high: $0.high, durationMs: $0.duration_ms) }
    }
    func takeLights() -> [ControllerLight] {
        var lights = [SLLight](repeating: SLLight(), count: 4)
        let count = sl_take_lights(handle, &lights, lights.count)
        return lights.prefix(count).map { ControllerLight(id: $0.id, red: $0.r, green: $0.g, blue: $0.b, player: $0.player) }
    }

    var stopReason: String? { Self.take(sl_stopped_reason(handle)) }
    var reconnectable: Bool { sl_reconnectable(handle) }
    var access: AccessFlags? { try? Self.decode(AccessFlags.self, Self.take(sl_permissions_json(handle))) }
    func reportPlayback(decoded: Int, errors: Int) { sl_report_playback(handle, UInt64(max(0, decoded)), UInt64(max(0, errors))) }
    var stats: LinkStats { (try? Self.decode(LinkStats.self, Self.take(sl_stats_json(handle)))) ?? LinkStats() }

    static func knownHosts() -> [HostEntry] {
        let saved = (try? decode([SavedHost].self, take(sl_known_hosts_json(dataDirectory)))) ?? []
        return saved.map { HostEntry(name: $0.display_name ?? $0.name, address: $0.preferred_addr ?? $0.last_addr,
                                    fingerprint: $0.fingerprint, online: false, lastUsed: $0.last_used ?? 0,
                                    wakes: !($0.wake_targets ?? []).isEmpty) }
            .sorted { $0.lastUsed == $1.lastUsed ? $0.name.localizedStandardCompare($1.name) == .orderedAscending : $0.lastUsed > $1.lastUsed }
    }

    static func discover() -> [HostEntry] {
        let found = (try? decode([DiscoveredHost].self, take(sl_discover_json(1_800)))) ?? []
        return found.map { HostEntry(name: $0.name, address: $0.addr, fingerprint: nil, online: true) }
    }

    /// Asks a sleeping host to wake, and returns the name of the other host that did the asking, if one
    /// did. Blocks for up to some seconds.
    static func wake(_ fingerprint: String, name: String) throws -> String? {
        var through: UnsafeMutablePointer<CChar>?
        let failure = take(sl_wake_host(dataDirectory, fingerprint, name, &through))
        let other = take(through)
        if let failure { throw ViewerError(failure) }
        return other
    }

    static func forget(_ fingerprint: String) { sl_forget_host(dataDirectory, fingerprint) }
    static func edit(_ fingerprint: String, name: String, address: String) -> Bool { sl_edit_host(dataDirectory, fingerprint, name, address) }
    static func pin() -> String? { take(sl_random_pin()) }

    /// This Mac's microphone on the PC (GAME-10). Record only while `microphone` is true.
    var supportsMicrophone: Bool { sl_supports_microphone(handle) }
    var microphone: Bool { sl_microphone(handle) }
    func setMicrophone(_ on: Bool) throws {
        var err: UnsafeMutablePointer<CChar>?
        guard sl_set_microphone(handle, on, &err) else { throw ViewerError(Self.take(err) ?? "The microphone could not be changed.") }
    }
    func pushMicrophone(_ pcm: UnsafeBufferPointer<Float>) { sl_push_microphone(handle, pcm.baseAddress, pcm.count) }

    /// Whether the host shows that this Mac records (DESK-15).
    var supportsRecordingNotice: Bool { sl_supports_recording_notice(handle) }

    /// Saves the stream into `url` from its next keyframe (DESK-15).
    func startRecording(_ url: URL) throws {
        var err: UnsafeMutablePointer<CChar>?
        guard sl_record_start(handle, url.path, &err) else { throw ViewerError(Self.take(err) ?? "Could not start recording.") }
    }

    /// Finishes the recording; nil when there was none.
    func stopRecording() -> RecordingStatus? { try? Self.decode(RecordingStatus.self, Self.take(sl_record_stop(handle))) }

    /// The recording as it goes; nil when there is none, as after the stream ended.
    func recordingStatus() -> RecordingStatus? { try? Self.decode(RecordingStatus.self, Self.take(sl_record_status(handle))) }

    /// The stream of `layout`'s monitors, as `request` asks, and each one's tile of the frame (DESK-7).
    static func layoutRequest(_ layout: MonitorLayout, _ request: StreamRequest) throws -> (StreamRequest, [ScreenTile]) {
        struct Reply: Decodable {
            struct Request: Decodable {
                struct Display: Decodable { let width, height: Int; let scale: Double }
                let display: Display
            }
            let request: Request
            let tiles: [ScreenTile]
        }
        let layoutJSON = String(decoding: try JSONEncoder().encode(layout), as: UTF8.self)
        let requestJSON = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
        var err: UnsafeMutablePointer<CChar>?
        guard let json = take(sl_layout_request(layoutJSON, requestJSON, &err)) else {
            throw ViewerError(take(err) ?? "These screens can't be streamed.")
        }
        let reply = try decode(Reply.self, json)
        let display = reply.request.display
        var made = request
        made.display = .init(width: display.width, height: display.height, fps: request.display.fps, scale: display.scale, virtual_display: true)
        return (made, reply.tiles)
    }

    static func decode<T: Decodable>(_ type: T.Type, _ json: String?) throws -> T {
        guard let json else { throw ViewerError("Streetlight returned no data.") }
        return try JSONDecoder().decode(type, from: Data(json.utf8))
    }

    private static func take(_ p: UnsafeMutablePointer<CChar>?) -> String? {
        guard let p else { return nil }
        defer { sl_string_free(p) }
        return String(cString: p)
    }
}

private let configureMedia: sl_configure_cb = { context, json in
    guard let context, let json,
          let info = try? CorePeer.decode(StreamInfo.self, String(cString: json)) else { return false }
    return Unmanaged<DesktopMedia>.fromOpaque(context).takeUnretainedValue().configure(info)
}

private let receiveVideo: sl_video_cb = { context, bytes, count, _, keyframe, wait in
    guard let context, let bytes, count > 0 else { return }
    let media = Unmanaged<DesktopMedia>.fromOpaque(context).takeUnretainedValue()
    media.video(UnsafeBufferPointer(start: bytes, count: count), keyframe: keyframe, wait: wait)
}

private let receiveAudio: sl_audio_cb = { context, bytes, count in
    guard let context, let bytes, count > 0 else { return }
    let media = Unmanaged<DesktopMedia>.fromOpaque(context).takeUnretainedValue()
    media.audio(UnsafeBufferPointer(start: bytes, count: count))
}

/// The viewer's support file (UX-4): numbers and events, no names, addresses, PINs or pictures.
enum SupportFile {
    static func save() {
        guard let pointer = sl_support_json() else { return }
        let report = String(cString: pointer)
        sl_string_free(pointer)
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "Streetlight viewer support.json"
        panel.message = "Versions, stream numbers and events. No names, addresses, PINs or pictures."
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do { try report.write(to: url, atomically: true, encoding: .utf8) } catch { NSAlert(error: error).runModal() }
    }
}
