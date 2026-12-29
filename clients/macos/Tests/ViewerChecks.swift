import AppKit
import AVFoundation
import Foundation
import GameController
import StreetlightCore
import SwiftUI

@main
struct ViewerChecks {
    @MainActor
    static func main() {
        do { try run() }
        catch {
            FileHandle.standardError.write(Data("\(error.localizedDescription)\n".utf8))
            exit(EXIT_FAILURE)
        }
    }

    @MainActor
    private static func run() throws {
        let args = Array(CommandLine.arguments.dropFirst())
        if args.first == "--lan" {
            guard args.count >= 2 else { throw ViewerError("Usage: --lan <address> [--hevc] [--virtual] [--require-audio] [--input-probe]") }
            let codec: Codec = args.contains("--hevc") ? .hevc : .h264
            try lan(args[1], codec: codec, virtual: args.contains("--virtual"),
                    requireAudio: args.contains("--require-audio"), inputProbe: args.contains("--input-probe"))
        } else if args.first == "--display-switch-smoke", args.count == 2 {
            try displaySwitchSmoke(args[1])
        } else if args.first == "--discover" {
            for host in CorePeer.discover() { print("\(host.name) \(host.address)") }
        } else if args.first == "--snapshot", args.count == 2 {
            try snapshot(args[1])
        } else if args.first == "--gui-smoke", args.count == 2 {
            try guiSmoke(args[1], reconnect: false)
        } else if args.first == "--gui-reconnect-smoke", args.count == 2 {
            try guiSmoke(args[1], reconnect: true)
        } else if args.first == "--host-fixture", args.count == 4, let control = UInt16(args[1]), let media = UInt16(args[2]) {
            try hostFixture(port: control, media: media, directory: args[3])
        } else if args.first == "--host-files-fixture", args.count == 5, let control = UInt16(args[1]), let media = UInt16(args[2]) {
            try hostFilesFixture(port: control, media: media, directory: args[3], mode: args[4])
        } else if args.first == "--host-lifecycle-fixture", args.count == 4, let control = UInt16(args[1]), let media = UInt16(args[2]) {
            try hostLifecycleFixture(port: control, media: media, directory: args[3])
        } else if args.first == "--capture-lab", args.count == 4, let control = UInt16(args[1]), let media = UInt16(args[2]) {
            try captureLab(port: control, media: media, directory: args[3])
        } else if args.first == "--capture-lab-window-check" {
            try captureLab()
        } else if args.first == "--host-permissions" {
            print("console_active=\(MacPermissions.consoleIsActive) screen=\(CGPreflightScreenCaptureAccess()) input=\(CGPreflightPostEventAccess())")
        } else if args.first == "--clipboard-checks" {
            let board = NSPasteboard(name: NSPasteboard.Name("Streetlight.test.\(UUID())"))
            defer { board.releaseGlobally() }
            let text = "Clipboard test\nनमस्ते 🌍\n"
            guard case .written = HostClipboardResult.exchange(text, pasteboard: board),
                  case let .read(data) = HostClipboardResult.exchange(nil, pasteboard: board),
                  data == Data(text.utf8),
                  case .invalid = HostClipboardResult.exchange(String(repeating: "🌍", count: 16_385), pasteboard: board),
                  board.string(forType: .string) == text else {
                throw ViewerError("Clipboard text or size limit check failed.")
            }
            let url = NSPasteboardItem()
            url.setString("file:///tmp/fixture", forType: .fileURL)
            board.clearContents()
            guard board.writeObjects([url]), case .empty = HostClipboardResult.exchange(nil, pasteboard: board)
            else { throw ViewerError("Non-text pasteboard data must not be coerced.") }
            print("Named clipboard passed Unicode, trailing newline, byte limit and non-text rejection.")
        } else {
            unit()
        }
    }

    private final class LifecycleCommands: @unchecked Sendable {
        private let lock = NSLock()
        private var queue: [String] = []
        func push(_ command: String) { lock.withLock { queue.append(command) } }
        func take() -> [String] {
            lock.withLock { defer { queue.removeAll() }; return queue }
        }
    }

    private struct LifecycleStatus: Codable, Equatable {
        let sharing, pending, streaming, audio: Bool
        let devices, starts: Int
        let format: String?
    }

    /// Uses the production shutdown path. Restarting creates a new service
    /// over the same scratch identity, never a new viewer authorization.
    private static func hostLifecycleFixture(port: UInt16, media: UInt16, directory: String) throws {
        guard port >= 1024, media >= 1024, port != media, (directory as NSString).isAbsolutePath else {
            throw ViewerError("Use alternate ports and an absolute scratch directory.")
        }
        let scratch = URL(fileURLWithPath: directory, isDirectory: true)
        let useIPv6 = ProcessInfo.processInfo.environment["STREETLIGHT_FIXTURE_IPV6_LOOPBACK"] == "1"
        let motionLab = ProcessInfo.processInfo.environment["STREETLIGHT_FIXTURE_MOTION"] == "1"
        func open() throws -> MacHostBridge {
            let fixture = MacHostBridge(source: .synthetic)
            try fixture.open(name: motionLab ? "Streetlight Mac motion lab" : "Streetlight Mac lifecycle lab",
                             audio: !motionLab, hevc: false,
                             port: port, mediaPort: media,
                             directory: scratch.appendingPathComponent("trust", isDirectory: true),
                             loopbackOnly: true, loopbackIPv6: useIPv6)
            return fixture
        }
        var fixture: MacHostBridge? = try open()
        defer { fixture?.close() }
        let commands = LifecycleCommands()
        DispatchQueue.global(qos: .utility).async {
            while let command = readLine() { commands.push(command) }
        }
        let snapshot = scratch.appendingPathComponent("status.json")
        var previous: LifecycleStatus?
        var starts = 0
        var paired = 0
        let end = Date(timeIntervalSinceNow: 360)
        while Date() < end {
            for command in commands.take() {
                switch command {
                case "stop":
                    fixture?.close()
                    fixture = nil
                case "reopen":
                    if fixture == nil { fixture = try open() }
                default:
                    if command.utf8.count == 4, command.utf8.allSatisfy({ (48...57).contains($0) }),
                       let fixture, let pending = fixture.status()?.pending {
                        _ = fixture.respond(pending.owner, pin: command)
                    }
                }
            }
            if let issue = fixture?.healthFailure { throw ViewerError(issue) }
            let status = fixture?.status()
            let streaming = status?.client != nil
            let format = status?.format.map { "\($0.width)x\($0.height)@\($0.fps)" }
            if streaming && (previous?.streaming != true || format != previous?.format) { starts += 1 }
            if let status { paired = status.devices.count }
            let next = LifecycleStatus(sharing: fixture != nil, pending: status?.pending != nil, streaming: streaming,
                                       audio: streaming && (status?.audio_packets ?? 0) > 0, devices: paired,
                                       starts: starts, format: format)
            if next != previous {
                try JSONEncoder().encode(next).write(to: snapshot, options: .atomic)
                previous = next
            }
            Thread.sleep(forTimeInterval: 0.05)
        }
    }

    /// Runs the production Mac host backend with a synthetic picture. Local
    /// consent is supplied by the isolated test driver and scratch-only paths.
    private static func hostFilesFixture(port: UInt16, media: UInt16, directory: String, mode: String) throws {
        guard port >= 1024, media >= 1024, (directory as NSString).isAbsolutePath,
              ["roundtrip", "revoke", "cancel"].contains(mode) else { throw ViewerError("Use alternate ports and a scratch directory.") }
        let scratch = URL(fileURLWithPath: directory, isDirectory: true)
        let source = scratch.appendingPathComponent("file-offer", isDirectory: true)
        let fixture = MacHostBridge(source: .synthetic)
        try fixture.open(name: "Streetlight Mac file lab", audio: false, hevc: false, port: port, mediaPort: media,
                         directory: scratch.appendingPathComponent("trust", isDirectory: true), labFiles: true)
        defer { fixture.close() }
        print("ready control=\(port) media=\(media)")
        fflush(stdout)
        DispatchQueue.global(qos: .utility).async { [weak fixture] in
            while let message = readLine(), let fixture {
                if let request = fixture.status()?.pending { _ = fixture.respond(request.owner, pin: message) }
            }
        }

        let end = Date(timeIntervalSinceNow: 360)
        var hadVideo = false
        var granted = false
        var offeredRoom: String?
        var approvedID: String?
        var finishedIncoming = false
        var finishedOutgoing = false
        var revoked = false
        var cancelled = false
        while Date() < end {
            if let issue = fixture.healthFailure { throw ViewerError(issue) }
            if let status = fixture.status(), let device = status.devices.first, let format = status.format {
                if !hadVideo {
                    hadVideo = true
                    print("Fixture video \(format.codec.rawValue) \(format.width)x\(format.height)@\(format.fps)")
                }
                if !granted {
                    guard status.files_room == nil, status.access?.fileSend == false, status.access?.fileReceive == false
                    else { throw ViewerError("File exchange was enabled without explicit host grants.") }
                    var rules = device.permissions
                    rules.fileSend = true
                    rules.fileReceive = true
                    guard fixture.setPolicy(device.fingerprint, rules: rules), fixture.status()?.files_room == nil
                    else { throw ViewerError("New file grants must not expand the current session.") }
                    granted = true
                    print("Fixture file policy saved")
                }
                if let room = status.files_room, let files = fixture.files(room: room) {
                    if offeredRoom != room {
                        try files.offer(source)
                        offeredRoom = room
                    }
                    if let transfer = files.snapshot() {
                        if let incoming = transfer.incoming {
                            if mode != "cancel" && incoming.phase == .pending && approvedID != incoming.id {
                                try files.approve(incoming.id, folder: scratch, alternateName: "upload")
                                approvedID = incoming.id
                            }
                            if incoming.phase == .complete && !finishedIncoming {
                                finishedIncoming = true
                                print("Fixture file complete ToHost \(incoming.done)")
                            }
                            if incoming.phase == .failed("Cancelled") && !cancelled {
                                cancelled = true
                                print("Fixture file transfer cancelled")
                            }
                        }
                        if let outgoing = transfer.outgoing {
                            if mode == "revoke" && !revoked && outgoing.phase == .ready && outgoing.done > 0 {
                                var rules = device.permissions
                                rules.fileSend = false
                                guard fixture.setPolicy(device.fingerprint, rules: rules) else { throw ViewerError("Could not revoke the file grant.") }
                                revoked = true
                                print("Fixture file grant revoked during read after \(outgoing.done)")
                            }
                            if outgoing.phase == .complete && !finishedOutgoing {
                                finishedOutgoing = true
                                print("Fixture file complete ToViewer \(outgoing.done)")
                            }
                        }
                    }
                }
            } else { hadVideo = false }
            fflush(stdout)
            Thread.sleep(forTimeInterval: 0.02)
        }
    }

    private static func displaySwitchSmoke(_ address: String) throws {
        let environment = ProcessInfo.processInfo.environment
        guard environment["STREETLIGHT_DATA_DIR"] != nil else { throw ViewerError("Use a scratch client directory.") }
        let (peer, welcome) = try CorePeer.connect(address)
        guard welcome.host_name.hasPrefix("Streetlight desktop lab ") else { throw ViewerError("Use an isolated test host.") }
        if !welcome.paired {
            guard let pin = environment["STREETLIGHT_TEST_PIN"] else { throw ViewerError("The lab must be paired first.") }
            try peer.pair(pin: pin)
        }
        let list = try peer.displays()
        guard list.all, let first = list.default_id, let second = list.displays.first(where: { $0.id != first })?.id else {
            throw ViewerError("This smoke test needs two shareable monitors.")
        }
        for target: RemoteDisplayTarget in [.display(first), .display(second), .all] {
            let media = DesktopMedia(muted: true) { [weak peer] in peer?.refreshPicture() }
            let stream = try peer.start(.init(display: .init(virtual_display: false), codec: .h264), media: media, target: target)
            defer { withExtendedLifetime(media) { peer.stop() } }
            peer.setBitrate(4_000)
            peer.refreshPicture()
            let deadline = Date(timeIntervalSinceNow: 5)
            while Date() < deadline && media.counts.video < 5 {
                RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.1))
                if let reason = peer.stopReason { throw ViewerError(reason) }
            }
            guard media.counts.video >= 5 && media.layer.sampleBufferRenderer.status == .rendering else {
                throw ViewerError("The Mac renderer did not receive a picture for \(target).")
            }
            print("PASS \(target): \(stream.label) decoded=\(media.counts.video)")
        }
    }

    @MainActor
    private static func captureLab(port: UInt16? = nil, media: UInt16? = nil, directory: String? = nil) throws {
        let app = NSApplication.shared
        app.setActivationPolicy(.regular)
        let needsCapture = port != nil
        guard !needsCapture || MacPermissions.canView || (CGRequestScreenCaptureAccess() && MacPermissions.canView) else {
            throw ViewerError("Authorize screen recording for the capture lab in System Settings, then relaunch it.")
        }
        let screen = NSScreen.main?.visibleFrame.size ?? NSSize(width: 1280, height: 720)
        let scale = min(1, (screen.width - 40) / 1280, (screen.height - 60) / 720)
        let rect = NSRect(x: 0, y: 0, width: 1280 * scale, height: 720 * scale)
        let window = NSWindow(contentRect: rect, styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.title = "Streetlight ScreenCaptureKit test pattern"
        window.collectionBehavior = [.moveToActiveSpace]
        let pattern = CaptureLabPattern(frame: rect)
        window.contentView = pattern
        window.center()
        window.makeKeyAndOrderFront(nil)
        window.orderFrontRegardless()
        app.activate(ignoringOtherApps: true)
        let timer = Timer(timeInterval: 1.0 / 30, repeats: true) { [weak pattern] _ in
            MainActor.assumeIsolated { pattern?.advance() }
        }
        RunLoop.current.add(timer, forMode: .common)
        defer { timer.invalidate(); window.close() }
        let result = CaptureLabResult()
        Task { @MainActor in
            do {
                // Wait for the Window Server to register our AppKit window.
                var windowID: CGWindowID?
                for _ in 0..<20 {
                    if window.windowNumber > 0 {
                        let id = CGWindowID(window.windowNumber)
                        let items = CGWindowListCopyWindowInfo(.optionIncludingWindow, id) as? [[String: Any]] ?? []
                        if let item = items.first,
                           item[kCGWindowOwnerPID as String] as? Int32 == ProcessInfo.processInfo.processIdentifier,
                           item[kCGWindowIsOnscreen as String] as? Bool == true {
                            windowID = id
                            break
                        }
                    }
                    try await Task.sleep(for: .milliseconds(125))
                }
                guard let windowID else { throw ViewerError("The capture lab window did not become visible.") }
                print("own test window visible")
                fflush(stdout)
                if let port, let media, let directory {
                    _ = try await HostCapture.findLabWindow(windowID)
                    print("ScreenCaptureKit resolved the isolated window")
                    fflush(stdout)
                    try await Task.detached(priority: .userInitiated) {
                        try hostFixture(port: port, media: media, directory: directory, source: .labWindow(windowID))
                    }.value
                }
            } catch {
                result.error = error
            }
            app.stop(nil)
            // An event wakes the event pump so it observes stop(_:).
            if let event = NSEvent.otherEvent(with: .applicationDefined, location: .zero, modifierFlags: [],
                                              timestamp: 0, windowNumber: 0, context: nil,
                                              subtype: 0, data1: 0, data2: 0) {
                app.postEvent(event, atStart: true)
            }
        }
        app.run()
        if let error = result.error { throw error }
    }

    private static func hostFixture(port: UInt16, media: UInt16, directory: String,
                                    source: MacHostBridge.Source = .synthetic) throws {
        guard port >= 1024, media >= 1024, (directory as NSString).isAbsolutePath else { throw ViewerError("Use alternate ports and a scratch directory.") }
        let fixture = MacHostBridge(source: source)
        let windowLab: Bool
        if case .labWindow = source { windowLab = true } else { windowLab = false }
        try fixture.open(name: windowLab ? "Streetlight Mac capture lab" : "Streetlight Mac synthetic lab",
                         audio: !windowLab, hevc: !windowLab, port: port, mediaPort: media,
                         directory: URL(fileURLWithPath: directory))
        defer { fixture.close() }
        print("ready control=\(port) media=\(media)")
        fflush(stdout)
        DispatchQueue.global(qos: .utility).async { [weak fixture] in
            while let message = readLine(), let fixture {
                if let waiting = fixture.status()?.pending { _ = fixture.respond(waiting.owner, pin: message) }
            }
        }
        let environment = ProcessInfo.processInfo.environment
        let allowed = environment["STREETLIGHT_TEST_PIN"]
        let duration = min(900, max(10, environment["STREETLIGHT_FIXTURE_SECONDS"].flatMap(Double.init) ?? 90))
        let end = Date(timeIntervalSinceNow: duration)
        var lastPending: UInt64?
        let first = Date()
        var previous: String?
        while Date() < end {
            if let issue = fixture.healthFailure { throw ViewerError(issue) }
            if let status = fixture.status() {
                if let waiting = status.pending, waiting.owner != lastPending {
                    lastPending = waiting.owner
                    if let allowed { _ = fixture.respond(waiting.owner, pin: allowed) }
                    print("pair request")
                    fflush(stdout)
                }
                if status.client != previous || (Int(Date().timeIntervalSince(first)*10) % 50 == 0 && status.client != nil) {
                    print("client=\(status.client ?? "none") video=\(status.video_frames) opus=\(status.audio_packets)")
                    previous = status.client
                    fflush(stdout)
                }
            }
            Thread.sleep(forTimeInterval: 0.1)
        }
    }

    @MainActor
    private static func guiSmoke(_ address: String, reconnect: Bool) throws {
        guard ProcessInfo.processInfo.environment["STREETLIGHT_DATA_DIR"] != nil else {
            throw ViewerError("Use the paired scratch STREETLIGHT_DATA_DIR for GUI checks.")
        }
        _ = NSApplication.shared
        let model = ViewerModel()
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 1080, height: 690),
                              styleMask: [.titled], backing: .buffered, defer: true)
        window.contentView = NSHostingView(rootView: ViewerWindow(model: model, preview: true))
        model.address = address
        model.muted = true
        model.connect()
        defer {
            var done = false
            model.end(onFinished: { done = true })
            let deadline = Date(timeIntervalSinceNow: 4)
            while !done && Date() < deadline { RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05)) }
            precondition(done, "GUI shutdown did not drain")
        }
        var verifiedInitial = false
        var verifiedDrop = false
        for _ in 0..<(reconnect ? 130 : 40) {
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.25))
            if let error = model.error { throw ViewerError(error) }
            if model.phase == .pairing { throw ViewerError("Pair the isolated host first with --lan.") }
            if verifiedInitial && model.phase == .reconnecting && !verifiedDrop {
                verifiedDrop = true
                print("DROP OBSERVED")
                fflush(stdout)
            }
            if let media = model.media, let info = model.info, model.phase == .viewing,
               media.layer.sampleBufferRenderer.status == .rendering, media.counts.video >= 60 {
                if !verifiedInitial {
                    precondition(!model.control && !model.focused && info.codec == .h264)
                    print("PASS GUI connected to pinned host, reached view-only mode, and rendered \(info.label)")
                    if !reconnect { return }
                    verifiedInitial = true
                    model.control = true // Don't focus the view or post any events.
                    print("READY FOR CONTROL-PATH DROP")
                    fflush(stdout)
                } else if verifiedDrop {
                    precondition(!model.control && !model.focused)
                    print("PASS GUI resumed the same paired host after a real timeout, in view-only mode")
                    return
                }
            }
        }
        throw ViewerError("The GUI did not reach a healthy viewing state.")
    }

    @MainActor
    private static func snapshot(_ path: String) throws {
        _ = NSApplication.shared
        let size = CGRect(x: 0, y: 0, width: 1080, height: 690)
        let window = NSWindow(contentRect: size, styleMask: [.titled], backing: .buffered, defer: true)
        window.appearance = NSAppearance(named: .darkAqua)
        let model = ViewerModel()
        let view = NSHostingView(rootView: ViewerWindow(model: model, preview: true).preferredColorScheme(.dark))
        window.contentView = view
        view.frame = size
        view.layoutSubtreeIfNeeded()
        guard let rep = view.bitmapImageRepForCachingDisplay(in: size) else { throw ViewerError("No preview bitmap") }
        view.cacheDisplay(in: size, to: rep)
        guard let png = rep.representation(using: .png, properties: [:]) else { throw ViewerError("No preview PNG") }
        try png.write(to: URL(fileURLWithPath: path), options: .atomic)
    }

    /// Controllers (GAME-5): Apple's readings in the shared core's layout and SDL's axes.
    private static func controllerChecks() {
        let pad = GCController.withExtendedGamepad().extendedGamepad!
        pad.buttonA.setValue(1)
        pad.dpad.setValueForXAxis(-1, yAxis: 1)
        pad.leftThumbstick.setValueForXAxis(0.5, yAxis: -1)
        pad.rightTrigger.setValue(1)
        let state = ControllerState.read(pad)
        precondition(state.buttons == (1 << 0) | (1 << 11) | (1 << 13), "A, up and left: \(state.buttons)")
        precondition(state.lx == 16383 && state.ly == -32767 && state.rt == 255 && state.lt == 0)
        // Turning about Apple's y is SDL's -z; gravity along Apple's -y is SDL's +y.
        let (gyro, accel) = controllerMotion(rate: GCRotationRate(x: 1, y: 2, z: 3), acceleration: GCAcceleration(x: 0, y: -1, z: 0))
        precondition(gyro == SIMD3(1, 3, -2) && abs(accel.y - 9.80665) < 0.001 && accel.x == 0)
        let touch = GCController.withExtendedGamepad().extendedGamepad!.dpad
        precondition(controllerFinger(touch) == nil, "a lifted finger")
        touch.setValueForXAxis(1, yAxis: 1)
        precondition(controllerFinger(touch) == SIMD2(65535, 0), "top right")
        touch.setValueForXAxis(-1, yAxis: -1)
        precondition(controllerFinger(touch) == SIMD2(0, 65535), "bottom left")
        precondition(ControllerLight(id: 0, red: 0, green: 0, blue: 0, player: 0x04).playerIndex == .index1)
        precondition(ControllerLight(id: 0, red: 0, green: 0, blue: 0, player: 0x1B).playerIndex == .index4)
        precondition(ControllerLight(id: 0, red: 0, green: 0, blue: 0, player: 0x1F).playerIndex == .indexUnset)
        print("Controller checks passed: buttons, sticks, triggers, motion axes, touchpad and player lights.")
    }

    /// Sharp text (DESK-5): this Mac decodes H.264 4:4:4, and the stream's layer shows it as it
    /// shows H.264.
    private static func sharpTextChecks() {
        precondition(Codec(rawValue: "H264444") == .sharp && Codec.sharp.label == "Sharp text")
        precondition(FullChroma.decode(Data([0, 0, 0, 1, 0x67])) == .noFormat)
        precondition(FullChroma.decodes, "this Mac should decode H.264 4:4:4")
        let info = try! JSONDecoder().decode(StreamInfo.self, from: Data(#"""
            {"width":64,"height":64,"fps":60,"codec":"H264444","audio_channels":0,"audio_sample_rate":48000}
            """#.utf8))
        let media = DesktopMedia(muted: true) {}
        precondition(media.configure(info))
        [UInt8](FullChroma.clip).withUnsafeBufferPointer { media.video($0, keyframe: true) }
        precondition(media.counts.video == 1 && media.counts.recovery == 0, "the 4:4:4 picture was not queued")
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.5))
        let renderer = media.layer.sampleBufferRenderer
        precondition(renderer.status != .failed, "the layer failed on 4:4:4: \(String(describing: renderer.error))")
        print("Sharp text: this Mac decodes H.264 4:4:4, and the stream's layer takes it.")
    }

    /// Saving the stream (DESK-15): the core's status, its file's name, and what it says.
    private static func recordingChecks() {
        let json = #"{"seconds":65.4,"bytes":1048576,"files":["/Users/me/Movies/Streetlight desk 2026-12-21 18.30.12.mkv","/Users/me/Movies/Streetlight desk 2026-12-21 18.30.12 (2).mkv"],"error":null}"#
        let status = try! JSONDecoder().decode(RecordingStatus.self, from: Data(json.utf8))
        precondition(status.mark == "● REC 1:05", status.mark)
        precondition(status.saved == "Saved 2 files, the first Streetlight desk 2026-12-21 18.30.12.mkv.", status.saved)
        let full = RecordingStatus(seconds: 3, bytes: 10, files: ["/a/b.mkv"], error: "No space left on device")
        precondition(full.saved == "Recording stopped: No space left on device. Saved b.mkv.", full.saved)
        precondition(RecordingStatus.starting.saved == "Nothing was recorded: no keyframe came.")
        let date = Calendar.current.date(from: DateComponents(year: 2026, month: 12, day: 21, hour: 18, minute: 30, second: 12))!
        precondition(RecordingStatus.fileName(host: "freya/den: PC", at: date) == "Streetlight freya-den- PC 2026-12-21 18.30.12.mkv")
        let room = #"{"viewers":[{"id":1,"name":"Desk","control":true,"you":false,"recording":true},{"id":2,"name":"Lap","control":false,"you":true}],"asking":[],"waiting":false}"#
        let decoded = try! JSONDecoder().decode(ViewerRoom.self, from: Data(room.utf8))
        precondition(decoded.viewers.map(\.recording) == [true, nil], "a host before DESK-15 says nothing")
        print("Recording checks passed: the core's status, the file's name, and what the viewer says.")
    }

    /// A monitor for each of this Mac's screens (DESK-7): a Retina laptop and a 1080p screen to
    /// its right whose top is higher, in AppKit's coordinates from the laptop's bottom left.
    private static func screenChecks() {
        let layout = ScreenLayout.layout([(CGRect(x: 0, y: 0, width: 1512, height: 982), 2),
                                          (CGRect(x: 1512, y: 0, width: 1920, height: 1080), 1)], mainHeight: 982)
        precondition(layout.monitors == [.init(x: 0, y: 0, pixel_width: 3024, pixel_height: 1964, scale_120: 240),
                                         .init(x: 1512, y: -98, pixel_width: 1920, pixel_height: 1080, scale_120: 120)])
        let target = String(decoding: try! JSONEncoder().encode(RemoteDisplayTarget.match(layout)), as: UTF8.self)
        precondition(target.hasPrefix(#"{"Match":{"monitors":[{"#), target)
        // Both at the laptop's scale: more than H.264 takes, so HEVC.
        let asked = StreamRequest(display: .init(virtual_display: true), codec: .h264)
        precondition((try? CorePeer.layoutRequest(layout, asked)) == nil, "H.264 can't take 6864 pixels across")
        let (request, tiles) = try! CorePeer.layoutRequest(layout, StreamRequest(display: .init(virtual_display: true), codec: .hevc))
        precondition((request.display.width, request.display.height, request.display.scale) == (6864, 2160, 2.0))
        precondition(tiles == [ScreenTile(x: 0, y: 196, width: 3024, height: 1964), ScreenTile(x: 3024, y: 0, width: 3840, height: 2160)], "\(tiles)")
        // The laptop's window shows its tile, filling the window; the rest of the frame is beyond it.
        let window = CGRect(x: 0, y: 0, width: 1512, height: 982)
        let shown = VideoGeometry.tiled(in: window, width: 6864, height: 2160, tile: tiles[0])!
        precondition(shown.visible == window && shown.picture == CGRect(x: 0, y: 0, width: 3432, height: 1080), "\(shown)")
        let corner = VideoGeometry.pointer(CGPoint(x: 0, y: 982), in: shown.picture)!
        precondition(corner.0 == 0 && corner.1 == UInt16((98.0 / 1080 * 65535).rounded()), "\(corner)")
        let right = VideoGeometry.tiled(in: CGRect(x: 0, y: 0, width: 1920, height: 1080), width: 6864, height: 2160, tile: tiles[1])!
        precondition(right.picture == CGRect(x: -1512, y: 0, width: 3432, height: 1080), "\(right)")
    }

    private static func unit() {
        let bounds = CGRect(x: 0, y: 0, width: 500, height: 400)
        let picture = VideoGeometry.picture(in: bounds, width: 1920, height: 1080)!
        precondition(picture == CGRect(x: 0, y: 59.375, width: 500, height: 281.25))
        precondition(VideoGeometry.pointer(CGPoint(x: 250, y: 30), in: picture) == nil)
        let center = VideoGeometry.pointer(CGPoint(x: 250, y: 200), in: picture)!
        precondition(center.0 == 32768 && center.1 == 32768)
        let sameRetina = VideoGeometry.pointer(CGPoint(x: 500, y: 400),
            in: VideoGeometry.picture(in: CGRect(x: 0, y: 0, width: 1000, height: 800), width: 1920, height: 1080)!)!
        precondition(center == sameRetina)
        let drag = VideoGeometry.pointer(CGPoint(x: 520, y: 10), in: picture, clamp: true)!
        precondition(drag.0 == 65535 && drag.1 == 65535)
        controllerChecks()
        screenChecks()
        recordingChecks()

        let actual = VideoGeometry.actual(in: bounds, width: 1920, height: 1080,
                                          backingScale: 2, pan: CGPoint(x: 500, y: -450))!
        precondition(actual.rect == CGRect(x: 0, y: -140, width: 960, height: 540))
        precondition(actual.pan == CGPoint(x: 230, y: -70))
        let hiDPI = CGRect(x: 0, y: 0, width: 1440, height: 900)
        let portrait = CGRect(x: -900, y: -120, width: 900, height: 1440)
        let canvas = hiDPI.union(portrait)
        let left = HostCapture.tile(portrait, in: canvas, width: 1170, height: 720)
        let right = HostCapture.tile(hiDPI, in: canvas, width: 1170, height: 720)
        precondition(left == CGRect(x: 0, y: 0, width: 450, height: 720))
        precondition(right == CGRect(x: 450, y: 210, width: 720, height: 450))
        precondition(MacHostInput.displayPoint(0, 0, in: canvas) == CGPoint(x: -900, y: -120))
        precondition(DesktopKeys.evdev[6] == 44 && DesktopKeys.evdev[16] == 21 && DesktopKeys.evdev[10] == 86)

        let bytes: [UInt8] = [0,0,0,1,0x67,0xbb,0,0,1,0x68,0xcc,0,0,0,1,0x65,0x0a,0,0,3,0,0x0b,0,0]
        bytes.withUnsafeBufferPointer { bytes in
            let ranges = AnnexB.units(bytes)
            precondition(ranges.count == 3)
            precondition(AnnexB.sample(bytes, ranges: ranges, codec: .h264) == Data([0,0,0,7,0x65,0x0a,0,0,3,0,0x0b]))
        }
        let hevc: [UInt8] = [0,0,1,0x40,1,0,0,1,0x42,1,0,0,1,0x44,1,0,0,1,0x26,1,0xab]
        hevc.withUnsafeBufferPointer {
            let ranges = AnnexB.units($0)
            precondition(ranges.map { AnnexB.type(hevc[$0.lowerBound], codec: .hevc) } == [32, 33, 34, 19])
            precondition(AnnexB.sample($0, ranges: ranges, codec: .hevc) == Data([0,0,0,3,0x26,1,0xab]))
        }
        precondition(DesktopKeys.evdev[0] == 30 && DesktopKeys.evdev[123] == 105 && DesktopKeys.evdev[62] == 97)
        sharpTextChecks()
        roomChecks()
        var wheel = DesktopScroll()
        precondition(wheel.add(x: -1, y: 1, precise: false) == (-120, 120))
        precondition(wheel.add(x: 0, y: 0.075, precise: true) == (0, 0))
        precondition(wheel.add(x: 0, y: 0.075, precise: true) == (0, 1))

        let peer = TestInput()
        let held = RemoteInput()
        held.peer = peer
        held.key(30, true)
        held.key(30, true)
        held.key(42, true)
        held.button(0, true)
        held.peer = nil
        precondition(peer.events == ["k30 true", "k42 true", "b0 true", "b0 false", "k30 false", "k42 false"])
        held.release()
        precondition(peer.events.count == 6)
        // Check that local authorization controls can recognize relayed input,
        // without delivering any keyboard event to the real desktop.
        let event = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: true)!
        precondition(!MacHostInput.isRelayed(NSEvent(cgEvent: event)!))
        MacHostInput.markRelayed(event)
        precondition(MacHostInput.isRelayed(NSEvent(cgEvent: event)!))
        // Session chat speaks the same JSON as the Rust core's ChatAction and ChatReply.
        func chatReply(_ json: String) -> ViewerChatReply? { try? JSONDecoder().decode(ViewerChatReply.self, from: Data(json.utf8)) }
        precondition(chatReply(#"{"Page":[{"id":3,"author":"Host","text":"hi"},{"id":4,"author":"Viewer","text":"yo"}]}"#)
            == .page([ViewerChatLine(id: 3, author: .host, text: "hi"), ViewerChatLine(id: 4, author: .viewer, text: "yo")]))
        precondition(chatReply(#"{"Posted":9}"#) == .posted && chatReply(#""Denied""#) == .denied
            && chatReply(#""RateLimited""#) == .rateLimited && chatReply(#""InvalidText""#) == .invalidText
            && chatReply(#""Closed""#) == .closed)
        precondition(String(decoding: try! JSONEncoder().encode(ViewerChatAction.since(4)), as: UTF8.self) == #"{"Since":4}"#)
        precondition(String(decoding: try! JSONEncoder().encode(ViewerChatAction.post("hi")), as: UTF8.self) == #"{"Post":"hi"}"#)
        precondition(ViewerChatAction.accepts("two\nlines") && !ViewerChatAction.accepts("  ")
            && !ViewerChatAction.accepts("bell\u{7}") && !ViewerChatAction.accepts(String(repeating: "x", count: 2049)))
        precondition(RemoteApp.launchable(#"[{"id":"desktop","name":"Desktop"},{"id":"steam:620","name":"Portal 2"}]"#)
            == [RemoteApp(id: "steam:620", name: "Portal 2")] && RemoteApp.launchable("not json").isEmpty)
        let png = Data(base64Encoded: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")!
        precondition(Image(artwork: png) != nil && Image(artwork: Data("<html>".utf8)) == nil
            && Image(artwork: Data([0xff, 0xd8, 0xff, 0])) == nil, "artwork accepts only pictures that decode")
        let kept = RemoteAppSession.decode(#"{"id":"steam:620","name":"Portal 2","live":false,"keep_seconds":240}"#)
        precondition(kept?.resumes("steam:620") == true && kept?.resumes("steam:1") == false && kept?.resumes(nil) == false
            && RemoteAppSession.decode("null") == nil && RemoteAppSession.decode("{}") == nil
            && RemoteAppSession.decode(#"{"id":"a","name":"A","live":true,"keep_seconds":null}"#)?.resumes("a") == false
            && RemoteAppSession.decode(#"{"id":"a","name":"A","live":false,"keep_seconds":1}"#)?.resumes("a") == false,
            "a dropped viewer resumes only its own kept game, with time left")
        focusAndMenus()
        pointerChecks()
        speakerChecks()
        resizeChecks()
        MainActor.assumeIsolated { clipboardChecks() }
        fileChecks()
        print("PASS geometry, codec framing, input mapping and labeling, chat wire, app list, artwork and kept games, and AppKit focus, drag and release")
    }

    /// The host's pointer drawn on the Mac, and the Mac's pointer taken while a game hides the
    /// host's (GAME-7). A stand-in lock: the checks never take the real pointer.
    /// Stereo, 5.1 and 7.1 from the host (GAME-9): what to ask for, the layouts the Mac plays
    /// them in, and the core's decoder.
    private static func speakerChecks() {
        precondition([1, 2, 6, 7, 8, 12].map { sl_audio_channels_for_speakers($0) } == [2, 2, 6, 6, 8, 8])
        precondition([2, 6, 8].allSatisfy { SpeakerLayout.layout($0)?.channelCount == AVAudioChannelCount($0) })
        precondition(SpeakerLayout.layout(6)?.layoutTag == kAudioChannelLayoutTag_WAVE_5_1_A)
        precondition(SpeakerLayout.layout(8)?.layoutTag == kAudioChannelLayoutTag_WAVE_7_1)
        precondition(SpeakerLayout.layout(4) == nil && sl_audio_decoder_new(4) == nil)
        let interleaved: [Float] = (0..<12).map(Float.init)  // 2 frames of 6 channels
        let planes = (0..<6).map { _ in UnsafeMutablePointer<Float>.allocate(capacity: 2) }
        planes.withUnsafeBufferPointer { pointers in
            interleaved.withUnsafeBufferPointer { SpeakerLayout.deinterleave($0, frames: 2, channels: 6, into: pointers.baseAddress!) }
        }
        precondition(planes[2][0] == 2 && planes[2][1] == 8 && planes[5][1] == 11, "one buffer per speaker")
        planes.forEach { $0.deallocate() }
        for channels in [2, 6, 8] {
            let decoder = sl_audio_decoder_new(UInt8(channels))!
            var pcm = [Float](repeating: 1, count: 5760 * channels)
            let frames = pcm.withUnsafeMutableBufferPointer { sl_audio_decode(decoder, nil, 0, $0.baseAddress, $0.count) }
            precondition(frames == 240 && pcm[..<(240 * channels)].allSatisfy { abs($0) < 0.01 }, "a lost packet: 5 ms of quiet")
            sl_audio_decoder_free(decoder)
        }
        // 5 ms packets that come unevenly play without a gap once the cushion fits them.
        var cushion = AudioCushion()
        precondition((0..<5).allSatisfy { cushion.packet(at: Double($0) * 0.005, quiet: false) == .hold })
        precondition(cushion.packet(at: 0.025, quiet: false) == .play)
        (0..<6).forEach { _ in cushion.played(at: 0.06) }
        precondition(cushion.packet(at: 0.08, quiet: false) == .hold && cushion.target == 8, "a short gap asks for more")
        precondition(cushion.packet(at: 5, quiet: false) == .hold && cushion.target == 8, "silence on the PC doesn't")
        precondition((0..<7).map { cushion.packet(at: 5 + Double($0) * 0.005, quiet: false) }.last == .play)
        precondition((0..<5).allSatisfy { _ in cushion.packet(at: 5.04, quiet: true) == .play })
        precondition(cushion.packet(at: 5.04, quiet: true) == .drop && cushion.packet(at: 5.04, quiet: false) == .play)
        // Bursts 40 ms apart, as over a mesh, for 20 s: gaps only while the cushion learns.
        var uneven = AudioCushion(), playing = 0, dry: [Double] = []
        for tick in 0..<4000 {
            let now = Double(tick) * 0.005
            if tick % 8 == 0 { for _ in 0..<8 {
                switch uneven.packet(at: now, quiet: false) {
                case .play: playing = playing == 0 ? uneven.target : playing + 1
                default: break
                }
            } }
            if playing > 0 { playing -= 1; uneven.played(at: now); if playing == 0 { dry.append(now) } }
        }
        precondition(dry.allSatisfy { $0 < 1 }, "sound still ran dry at \(dry)")
        print("Speaker checks passed: stereo, 5.1 and 7.1 asked for, laid out and decoded.")
    }

    /// The size a window asks the host's monitor for (DESK-2): whole, even pixels.
    /// Formatted text and pictures each way (DESK-3), on a pasteboard of the checks' own.
    @MainActor private static func clipboardChecks() {
        let board = NSPasteboard(name: .init("dev.streetlight.checks.\(UUID().uuidString)"))
        defer { board.releaseGlobally() }
        let png = Data(base64Encoded: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")!
        ClipContent.picture(png).put(on: board)
        precondition(ClipContent.local(board) == .picture(png), "a picture comes back as the same PNG")
        precondition(board.data(forType: .tiff) != nil, "and older apps get TIFF")

        let html = "<p><b>Bold</b> and <i>italic</i></p>"
        ClipContent.formatted(html: html, plain: "Bold and italic").put(on: board)
        precondition(ClipContent.local(board) == .formatted(html: html, plain: "Bold and italic"))
        let rtf = board.data(forType: .rtf).flatMap { NSAttributedString(rtf: $0, documentAttributes: nil) }
        precondition(rtf?.string.contains("Bold and italic") == true, "TextEdit gets RTF")

        // TextEdit copies RTF and plain text, no HTML.
        let styled = NSAttributedString(string: "Styled", attributes: [.font: NSFont.boldSystemFont(ofSize: 12)])
        board.declareTypes([.rtf, .string], owner: nil)
        board.setData(styled.rtf(from: NSRange(location: 0, length: 6))!, forType: .rtf)
        board.setString("Styled", forType: .string)
        guard case .formatted(let fromRTF, "Styled") = ClipContent.local(board) else { preconditionFailure("RTF is formatted text") }
        precondition(fromRTF.contains("Styled") && fromRTF.lowercased().contains("<html"), "as HTML")

        // A copied file brings its icon: the file's name is what's meant.
        board.declareTypes([.fileURL, .tiff, .string], owner: nil)
        board.setString("file:///tmp/notes.txt", forType: .fileURL)
        board.setData(NSBitmapImageRep(data: png)!.tiffRepresentation!, forType: .tiff)
        board.setString("notes.txt", forType: .string)
        precondition(ClipContent.local(board) == .text("notes.txt"))

        ClipContent.text("plain").put(on: board)
        precondition(ClipContent.local(board) == .text("plain"))
        board.clearContents()
        precondition(ClipContent.local(board) == nil)
        precondition([ClipContent.text(""), .picture(png), .formatted(html: "", plain: nil)].map(\.kind)
            == ["text", "picture", "formatted text"])
        print("Clipboard checks passed: formatted text, RTF and pictures each way, and a file's icon left out.")
    }

    /// What the panel shows of the host's offer, and a transfer's failure in words (DESK-4).
    private static func fileChecks() {
        let file = try? FileOfferSummary(json: #"{"id":7,"manifest":{"name":"report.pdf","contents":{"File":{"size":4096}}}}"#)
        precondition(file?.name == "report.pdf" && file?.size == 4096 && file?.folder == false)
        let folder = try? FileOfferSummary(json: #"{"id":8,"manifest":{"name":"photos","contents":{"Folder":[{"path":["a"],"kind":"Directory"},{"path":["a","b.jpg"],"kind":{"File":{"size":10}}},{"path":["c.jpg"],"kind":{"File":{"size":5}}}]}}}"#)
        precondition(folder?.folder == true && folder?.size == 15, "a folder's size is its files'")
        precondition((try? FileOfferSummary(json: "{}")) == nil && (try? FileOfferSummary(json: "not json")) == nil)
        precondition(FileJobFailure.describe("file transfer failed: DestinationExists").hasPrefix("Something with that name"))
        precondition(FileJobFailure.describe("") == "The transfer did not complete.")
        precondition(FileJobFailure.describe("desktop session changed") == "desktop session changed", "unknown text as it is")
        print("File checks passed: the host's offer for the panel, and failures in words.")
    }

    /// DESK-6: a room as the host sends it, and the asks the viewer in control hasn't seen.
    private static func roomChecks() {
        let json = #"{"viewers":[{"id":1,"name":"Desk","control":true,"you":true},{"id":4,"name":"iPad","control":false,"you":false}],"asking":[{"id":7,"name":"Phone","control":false}],"waiting":false}"#
        guard let room = try? JSONDecoder().decode(ViewerRoom.self, from: Data(json.utf8)) else { preconditionFailure("room") }
        precondition(room.inControl && room.controller?.name == "Desk" && room.viewers.count == 2)
        precondition(room.newAsks(since: nil).map(\.id) == [7] && room.newAsks(since: room).isEmpty)
        precondition(DesktopCapabilities(codecs: [], mirror: false, virtual_display: false, keyboard_mouse: false, audio: false, extensions: [24]).multiViewer)
        precondition(room.play == nil && !room.playsAlong && room.viewers[1].playing == nil, "a host before GAME-13 says nothing")
        let along = #"{"viewers":[{"id":1,"name":"Desk","control":true,"you":false,"playing":false,"asks_to_play":false},{"id":4,"name":"iPad","control":false,"you":true,"playing":true,"asks_to_play":false}],"asking":[],"waiting":false,"play":{"you":true,"waiting":false,"allowed":true}}"#
        guard let playing = try? JSONDecoder().decode(ViewerRoom.self, from: Data(along.utf8)) else { preconditionFailure("room with players") }
        precondition(playing.playsAlong && playing.askingToPlay.isEmpty && playing.viewers[1].playing == true)
        print("Viewer checks passed: the room decodes, and asks show once.")
    }

    private static func resizeChecks() {
        precondition(VideoGeometry.pixels(of: CGSize(width: 1280, height: 720), scale: 2) == (2560, 1440))
        precondition(VideoGeometry.pixels(of: CGSize(width: 1000.6, height: 601), scale: 1) == (1000, 600), "even")
        precondition(VideoGeometry.pixels(of: CGSize(width: -3, height: 0), scale: 2) == (0, 0))
        precondition(ViewerModel.VirtualResolution.window.dimensions == (1920, 1080), "before the window has a size")
        print("Resize checks passed: the window's size in even pixels.")
    }

    private static func pointerChecks() {
        let picture = CGRect(x: 0, y: 59.375, width: 500, height: 281.25)
        let source = CGSize(width: 1920, height: 1080)
        precondition(VideoGeometry.viewPoint(x: 960, y: 540, source: source, in: picture) == CGPoint(x: 250, y: 200))
        precondition(VideoGeometry.viewPoint(x: 0, y: 0, source: source, in: picture) == CGPoint(x: 0, y: 340.625))
        let frame = VideoGeometry.pointerFrame(at: CGPoint(x: 250, y: 200), image: CGSize(width: 32, height: 32),
                                               hotspot: CGPoint(x: 8, y: 4), source: source, in: picture)
        let scale = 500.0 / 1920
        precondition(abs(frame.minX - (250 - 8 * scale)) < 1e-9 && abs(frame.maxY - (200 + 4 * scale)) < 1e-9
                     && abs(frame.width - 32 * scale) < 1e-9 && abs(frame.height - 32 * scale) < 1e-9, "hotspot on the point")
        precondition(PointerImage(id: 1, rgba: Data(count: 15), width: 2, height: 2, hotspot: .zero) == nil, "short image")
        let image = PointerImage(id: 1, rgba: Data(repeating: 255, count: 16), width: 2, height: 2, hotspot: .zero)!
        precondition(image.image.width == 2 && image.size == CGSize(width: 2, height: 2))

        _ = NSApplication.shared
        let window = FocusWindow(contentRect: CGRect(x: 0, y: 0, width: 500, height: 400),
                                 styleMask: [.titled], backing: .buffered, defer: true)
        let held = RemoteInput(), peer = TestInput(), host = TestPointer(), lock = TestLock()
        held.peer = peer
        let view = StreamNSView(input: held, lock: lock)
        window.contentView = view
        view.setVideo(DesktopMedia(muted: true, askForKeyframe: {}), width: 1920, height: 1080)
        view.pointerSource = host
        view.followPointer()
        precondition(view.drawnPointer.map { abs($0.minX - 250) < 1e-9 && abs($0.maxY - 200) < 1e-9 } == true, "at the host's pointer")
        func mouse(_ kind: NSEvent.EventType, x: Double, y: Double) -> NSEvent {
            NSEvent.mouseEvent(with: kind, location: CGPoint(x: x, y: y), modifierFlags: [], timestamp: 2,
                               windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: 1, pressure: 1)!
        }
        func motion(_ dx: Int64, _ dy: Int64) -> NSEvent {
            let event = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: .zero, mouseButton: .left)!
            event.setIntegerValueField(.mouseEventDeltaX, value: dx)
            event.setIntegerValueField(.mouseEventDeltaY, value: dy)
            return NSEvent(cgEvent: event)!
        }
        view.control = true
        view.mouseDown(with: mouse(.leftMouseDown, x: 100, y: 150))
        view.mouseUp(with: mouse(.leftMouseUp, x: 100, y: 150))
        view.followPointer()
        precondition(view.drawnPointer.map { abs($0.minX - 100) < 1e-9 && abs($0.maxY - 150) < 1e-9 } == true,
                     "under this Mac's pointer while it controls the host")
        host.now.visible = false
        view.followPointer()
        precondition(!view.capturing && view.drawnPointer == nil, "hidden, but no game took the mouse yet")
        host.now.captured = true
        view.relativeAllowed = false
        view.followPointer()
        precondition(!view.capturing, "not while the stream shows every monitor")
        view.relativeAllowed = true
        view.followPointer()
        precondition(view.capturing && lock.locks == 1 && view.drawnPointer == nil)
        let points = peer.events.filter { $0.hasPrefix("p") }.count
        view.mouseMoved(with: motion(3, -2))
        view.mouseDown(with: mouse(.leftMouseDown, x: 100, y: 150))
        view.mouseUp(with: mouse(.leftMouseUp, x: 100, y: 150))
        precondition(peer.events.contains("m3 -2") && peer.events.filter { $0.hasPrefix("p") }.count == points,
                     "relative motion and clicks, no positions: \(peer.events)")
        host.now = HostPointer(x: 480, y: 270, source: source, shapeID: 1, visible: true, captured: false)
        view.followPointer()
        precondition(!view.capturing && lock.unlocks == [true], "let go where the host's pointer showed")
        precondition(view.drawnPointer.map { abs($0.minX - 125) < 1e-9 } == true)
        host.now.captured = true
        host.now.visible = false
        view.followPointer()
        precondition(view.capturing && lock.locks == 2)
        NotificationCenter.default.post(name: NSMenu.didBeginTrackingNotification, object: nil)
        precondition(!view.capturing && lock.unlocks == [true, false], "losing focus lets go where it is")
        view.followPointer()
        precondition(!view.capturing, "not again until this Mac takes control again")
        window.contentView = nil
        print("Pointer checks passed: drawn at the host's pointer and this Mac's, a game taking the mouse and letting go.")
    }

    private static func focusAndMenus(upstream: InputPeer? = nil) {
        // No visible window, global event posting, or real remote peer. Exercise
        // AppKit responder changes with synthetic events scoped to this view.
        _ = NSApplication.shared
        let window = FocusWindow(contentRect: CGRect(x: 0, y: 0, width: 500, height: 400),
                                 styleMask: [.titled], backing: .buffered, defer: true)
        let held = RemoteInput(), peer = TestInput(upstream: upstream)
        held.peer = peer
        let view = StreamNSView(input: held)
        window.contentView = view
        let media = DesktopMedia(muted: true, askForKeyframe: {})
        view.setVideo(media, width: 1920, height: 1080)
        func mouse(_ kind: NSEvent.EventType, x: Double, y: Double) -> NSEvent {
            NSEvent.mouseEvent(with: kind, location: CGPoint(x: x, y: y), modifierFlags: [], timestamp: 2,
                               windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: 1, pressure: 1)!
        }
        func key(_ kind: NSEvent.EventType) -> NSEvent {
            NSEvent.keyEvent(with: kind, location: .zero, modifierFlags: [], timestamp: 2, windowNumber: window.windowNumber,
                             context: nil, characters: "a", charactersIgnoringModifiers: "a", isARepeat: false, keyCode: 0)!
        }
        view.mouseDown(with: mouse(.leftMouseDown, x: 250, y: 200)) // view only
        view.control = true
        view.mouseDown(with: mouse(.leftMouseDown, x: 250, y: 12)) // letterbox
        precondition(peer.events.isEmpty)
        view.mouseDown(with: mouse(.leftMouseDown, x: 250, y: 200))
        precondition(window.firstResponder === view && held.buttons == [0])
        let shift = NSEvent.keyEvent(with: .flagsChanged, location: .zero,
            modifierFlags: NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.shift.rawValue | 0x02),
            timestamp: 2, windowNumber: window.windowNumber, context: nil,
            characters: "", charactersIgnoringModifiers: "", isARepeat: false, keyCode: 56)!
        view.flagsChanged(with: shift)
        view.keyDown(with: key(.keyDown))
        view.mouseDragged(with: mouse(.leftMouseDragged, x: 520, y: 10))
        precondition(held.keys == [30, 42] && peer.events.contains("p65535 65535"))
        NotificationCenter.default.post(name: NSMenu.didBeginTrackingNotification, object: nil)
        precondition(window.firstResponder !== view && held.keys.isEmpty && held.buttons.isEmpty)
        let count = peer.events.count
        view.keyDown(with: key(.keyDown))
        precondition(peer.events.count == count)
        precondition(ReleaseShortcut.matches(6, [.control, .option, .shift, .capsLock]))
        precondition(!ReleaseShortcut.matches(6, [.control, .option]) && !ReleaseShortcut.matches(7, [.control, .option, .shift]))
        if upstream != nil {
            view.mouseDown(with: mouse(.leftMouseDown, x: 250, y: 200))
            view.mouseUp(with: mouse(.leftMouseUp, x: 250, y: 200))
            peer.scroll(0, 120)
        }
        window.contentView = nil
    }

    private static func lan(_ address: String, codec: Codec, virtual: Bool, requireAudio: Bool, inputProbe: Bool) throws {
        guard ProcessInfo.processInfo.environment["STREETLIGHT_DATA_DIR"] != nil else {
            throw ViewerError("Use a scratch STREETLIGHT_DATA_DIR for LAN tests.")
        }
        let (peer, welcome) = try CorePeer.connect(address)
        if inputProbe && !welcome.host_name.hasPrefix("Streetlight desktop lab ") {
            throw ViewerError("The input probe only runs against an isolated Streetlight desktop lab host.")
        }
        if !welcome.paired {
            guard let pin = ProcessInfo.processInfo.environment["STREETLIGHT_TEST_PIN"] else {
                throw ViewerError("Unpaired test host. Set STREETLIGHT_TEST_PIN and approve that PIN on the isolated host.")
            }
            try peer.pair(pin: pin)
        }
        let media = DesktopMedia(muted: true) { [weak peer] in peer?.refreshPicture() }
        let info = try peer.start(.init(display: .init(virtual_display: virtual), codec: codec,
                                       app: inputProbe ? "mac-input-probe" : nil), media: media)
        defer { withExtendedLifetime(media) { peer.stop() } }
        for iteration in 0..<18 {
            if iteration == 5 { peer.refreshPicture() }
            if inputProbe && iteration == 8 { focusAndMenus(upstream: peer) }
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.5))
            if let reason = peer.stopReason { throw ViewerError(reason) }
        }
        let counts = media.counts, stats = peer.stats
        let rendered = media.layer.sampleBufferRenderer.status == .rendering
        print("host=\(welcome.host_name) previously_paired=\(welcome.paired) stream=\(info.label)")
        print("renderer_running=\(rendered) submitted=\(counts.video) audio_decoded=\(counts.audio) recovery=\(counts.recovery) idr_requests=\(stats.idr_requests) keyframes=\(stats.keyframes) fps=\(stats.fps) lost=\(stats.frames_lost) recovered=\(stats.frames_recovered)")
        if let warning = media.audioWarning { print(warning) }
        guard rendered, counts.video >= 25, stats.idr_requests > 0, stats.keyframes >= 2,
              !requireAudio || counts.audio > 0 else {
            throw ViewerError("Native media smoke criteria were not met.")
        }
    }
}

private final class TestInput: InputPeer {
    private let upstream: InputPeer?
    init(upstream: InputPeer? = nil) { self.upstream = upstream }
    var events: [String] = []
    func key(_ code: UInt16, _ down: Bool) { events.append("k\(code) \(down)"); upstream?.key(code, down) }
    func button(_ number: UInt8, _ down: Bool) { events.append("b\(number) \(down)"); upstream?.button(number, down) }
    func point(_ x: UInt16, _ y: UInt16) { events.append("p\(x) \(y)"); upstream?.point(x, y) }
    func moveBy(_ dx: Int32, _ dy: Int32) { events.append("m\(dx) \(dy)"); upstream?.moveBy(dx, dy) }
    func scroll(_ x: Int32, _ y: Int32) { upstream?.scroll(x, y) }
}

private final class TestPointer: PointerSource {
    var now = HostPointer(x: 960, y: 540, source: CGSize(width: 1920, height: 1080), shapeID: 1, visible: true, captured: false)
    func pointer() -> HostPointer? { now }
    func pointerImage(_ id: UInt32) -> PointerImage? {
        PointerImage(id: id, rgba: Data(repeating: 255, count: 32 * 32 * 4), width: 32, height: 32, hotspot: .zero)
    }
}

private final class TestLock: LocalPointerLock {
    var locks = 0
    /// Whether each unlock had somewhere to put the pointer
    var unlocks: [Bool] = []
    func lock() { locks += 1 }
    func unlock(at point: CGPoint?) { unlocks.append(point != nil) }
}

private final class FocusWindow: NSWindow {
    override var isKeyWindow: Bool { true }
}

@MainActor
private final class CaptureLabResult {
    var error: Error?
}

@MainActor
private final class CaptureLabPattern: NSView {
    private var phase = 0

    func advance() { phase += 1; needsDisplay = true }

    override func draw(_ dirtyRect: NSRect) {
        let colors: [NSColor] = [.black, .red, .green, .yellow, .blue, .magenta, .cyan, .white]
        let bar = bounds.width / Double(colors.count)
        for (index, color) in colors.enumerated() {
            color.setFill()
            NSRect(x: Double(index) * bar, y: 0, width: bar.rounded(.up), height: bounds.height).fill()
        }
        let width = bounds.width * 0.16
        let travel = max(1, Int(bounds.width - width))
        NSColor.black.setFill()
        NSRect(x: CGFloat(phase * 7 % travel), y: bounds.height * 0.42,
               width: width, height: bounds.height * 0.16).fill()
    }
}
