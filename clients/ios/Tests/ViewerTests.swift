import AVFoundation
import GameController
import UniformTypeIdentifiers
import XCTest
import SwiftUI
@testable import Streetlight

final class ViewerAddressTests: XCTestCase {
    func testFileOfferPreservesOpaqueIdentityAndRejectsPathComponents() throws {
        let json = #"{"id":18446744073709551615,"manifest":{"name":"資料","contents":{"Folder":[{"path":["nested"],"kind":"Directory"},{"path":["nested","note.txt"],"kind":{"File":{"size":65537}}}]}}}"#
        let offer = try XCTUnwrap(ViewerFileOffer.read(json))
        XCTAssertEqual(offer.name, "資料")
        XCTAssertEqual(offer.size, 65537)
        XCTAssertTrue(offer.isFolder)
        XCTAssertEqual(offer.json, json)
        XCTAssertNil(try ViewerFileOffer.read("null"))
        XCTAssertThrowsError(try ViewerFileOffer.read(json.replacingOccurrences(of: "資料", with: "../escape")))
    }

    func testScopedFileCopyKeepsExistingItemAndCanSaveUnderNewName() throws {
        let manager = FileManager.default
        let workspace = try ViewerFileWorkspace()
        let output = workspace.directory.appendingPathComponent("save", isDirectory: true)
        try manager.createDirectory(at: output, withIntermediateDirectories: false)
        let source = workspace.directory.appendingPathComponent("example.bin")
        let bytes = Data(repeating: 0xc9, count: 131_073)
        try bytes.write(to: source)
        let existing = output.appendingPathComponent(source.lastPathComponent)
        let original = Data("original".utf8)
        try original.write(to: existing)
        let run = ViewerFileRun { true }
        XCTAssertThrowsError(try ViewerFileIO.copyLocal(source, to: output, run: run)) {
            XCTAssertEqual($0 as? ViewerFileError, .collision)
        }
        XCTAssertEqual(try Data(contentsOf: existing), original)
        try ViewerFileIO.copyLocal(source, to: output, name: "new.bin", run: run)
        XCTAssertEqual(try Data(contentsOf: output.appendingPathComponent("new.bin")), bytes)
        XCTAssertEqual(run.progress.done, UInt64(bytes.count))
        run.cancel()
        XCTAssertThrowsError(try ViewerFileIO.copyLocal(source, to: output, name: "cancelled.bin", run: run))
        XCTAssertFalse(manager.fileExists(atPath: output.appendingPathComponent("cancelled.bin").path))
    }

    func testGamepadSnapshotUsesStreetlightButtonBits() throws {
        let snapshot = GCController.withExtendedGamepad()
        let pad = try XCTUnwrap(snapshot.extendedGamepad)
        XCTAssertTrue(ViewerGamepadState.read(pad).neutral)
        pad.buttonA.setValue(1)
        pad.rightShoulder.setValue(1)
        pad.rightTrigger.setValue(0.5)
        let state = ViewerGamepadState.read(pad)
        XCTAssertEqual(state.buttons, (1 << 0) | (1 << 5))
        XCTAssertEqual(state.rt, 127)
        XCTAssertFalse(state.neutral)
    }

    @MainActor func testTheOnScreenControllerLeavesTheRestOfThePictureAlone() throws {
        let layout = TouchLayout(controls: [.init(control: "a", x: -60, y: -60), .init(control: "left_stick", x: 90, y: -90)])
        XCTAssertEqual(TouchLayout.parse(layout.json), layout)
        let view = TouchControlsView(frame: CGRect(x: 0, y: 0, width: 800, height: 400))
        view.show(layout, editing: false, selected: nil)
        view.layoutIfNeeded()
        XCTAssertTrue(view.point(inside: CGPoint(x: 740, y: 340), with: nil))
        XCTAssertFalse(view.point(inside: CGPoint(x: 400, y: 200), with: nil))
        // Dragged past the middle, a control is measured from the edges it's nearest now.
        view.show(layout, editing: true, selected: "a")
        view.drag(0, to: CGPoint(x: 100, y: 5))
        XCTAssertEqual(view.layout.controls[0].x, 100)
        XCTAssertEqual(view.layout.controls[0].y, 27)

        let pad = TouchPad(layout)
        pad.resize(CGSize(width: 800, height: 400))
        XCTAssertTrue(pad.finger(1, 0, CGPoint(x: 740, y: 340)))
        XCTAssertTrue(pad.finger(2, 0, CGPoint(x: 90, y: 310)))
        pad.finger(2, 1, CGPoint(x: 90, y: 100))
        XCTAssertEqual(pad.state, ViewerGamepadState(buttons: 1, lx: 0, ly: 32767, rx: 0, ry: 0, lt: 0, rt: 0))
        pad.clear()
        XCTAssertTrue(pad.state.neutral)
        XCTAssertEqual(TouchControlsView.turns(.landscapeRight), 1)
    }

    /// What SwiftUI does with a touch beside the controls: it must reach the view underneath.
    @MainActor func testTouchesBesideTheControlsReachThePicture() throws {
        struct Below: UIViewRepresentable {
            let view: UIView
            func makeUIView(context: Context) -> UIView { view }
            func updateUIView(_ view: UIView, context: Context) {}
        }
        let below = UIView(), above = TouchControlsView()
        above.show(TouchLayout(controls: [.init(control: "a", x: 60, y: 60)]), editing: false, selected: nil)
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 400, height: 400))
        window.rootViewController = UIHostingController(rootView: ZStack { Below(view: below); Below(view: above) }.ignoresSafeArea())
        window.isHidden = false
        window.layoutIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        XCTAssertTrue(window.hitTest(above.convert(CGPoint(x: 60, y: 60), to: window), with: nil) === above)
        XCTAssertTrue(window.hitTest(above.convert(CGPoint(x: 200, y: 200), to: window), with: nil) === below)
    }

    func testRumbleCommandMapsToMotorStrengthAndTime() {
        let full = ViewerRumble(id: 0, low: 65535, high: 0, durationMs: 400)
        XCTAssertEqual(full.lowIntensity, 1)
        XCTAssertEqual(full.highIntensity, 0)
        XCTAssertEqual(full.duration, 0.4, accuracy: 0.0001)
    }

    @MainActor
    func testRumbleIgnoresControllersWithoutMotors() {
        let motors = ViewerRumbleMotors(GCController.withExtendedGamepad())
        motors.play(.init(id: 0, low: 40_000, high: 1_000, durationMs: 1000))
        motors.play(.init(id: 0, low: 0, high: 0, durationMs: 0))
        motors.stop()
    }

    /// Formatted text and pictures from the desktop (DESK-3) land as other apps paste them, and the
    /// paste button's items come back as the richest thing in them.
    func testRichClipboardPutsEachFormAndReadsThePasteButtonsItems() async throws {
        let board = try XCTUnwrap(UIPasteboard.withUniqueName())
        defer { UIPasteboard.remove(withName: board.name) }
        let png = try XCTUnwrap(Data(base64Encoded: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="))
        ClipContent.formatted(html: "<b>Bold</b>", plain: "Bold").put(on: board)
        XCTAssertEqual(board.string, "Bold")
        XCTAssertEqual(board.value(forPasteboardType: UTType.html.identifier) as? String, "<b>Bold</b>")
        ClipContent.picture(png).put(on: board)
        XCTAssertEqual(board.data(forPasteboardType: UTType.png.identifier), png)

        let formatted = NSItemProvider()
        formatted.registerDataRepresentation(forTypeIdentifier: UTType.html.identifier, visibility: .all) { done in
            done(Data("<i>x</i>".utf8), nil); return nil
        }
        formatted.registerObject("x" as NSString, visibility: .all)
        let pasted = await ClipContent.pasted([formatted])
        XCTAssertEqual(pasted, .formatted(html: "<i>x</i>", plain: "x"))
        let picture = NSItemProvider(item: png as NSData, typeIdentifier: UTType.png.identifier)
        let pastedPicture = await ClipContent.pasted([picture])
        XCTAssertEqual(pastedPicture, .picture(png))
        let none = await ClipContent.pasted([])
        XCTAssertNil(none)
    }

    func testOwnMonitorTakesTheScreensShapeWithinThePictureMode() {
        let landscape = CGSize(width: 2388, height: 1668)
        let portrait = CGSize(width: 1668, height: 2388)
        guard let wide = ViewerPictureMode.standard.fit(landscape), let tall = ViewerPictureMode.standard.fit(portrait) else {
            return XCTFail("a screen gets a monitor")
        }
        XCTAssertEqual(wide.0, 1030)
        XCTAssertEqual(wide.1, 720)
        XCTAssertEqual(tall.0, 720, "turned with the screen")
        XCTAssertEqual(tall.1, 1030)
        let smooth = ViewerPictureMode.highMotion.fit(landscape)
        XCTAssertEqual(smooth?.0, 1546)
        XCTAssertEqual(smooth?.1, 1080)
        let small = ViewerPictureMode.highMotion.fit(CGSize(width: 1001, height: 601))
        XCTAssertEqual(small?.0, 1000, "even pixels, never larger than the screen")
        XCTAssertEqual(small?.1, 600)
        XCTAssertNil(ViewerPictureMode.standard.fit(.zero))
    }

    func testSurroundLayoutsDecodeIntoOneBufferPerSpeaker() {
        XCTAssertNil(SpeakerLayout.layout(4))
        XCTAssertNil(SpeakerLayout.Decoder(channels: 4))
        for channels in [2, 6, 8] {
            let decoder = try! XCTUnwrap(SpeakerLayout.Decoder(channels: channels))
            XCTAssertEqual(decoder.format.channelCount, AVAudioChannelCount(channels))
            let concealed = try! XCTUnwrap(decoder.decode(Data()))
            XCTAssertEqual(concealed.frameLength, 240)
        }
    }

    func testAudioBudgetLimitsQueuedAndScheduledWorkAcrossEpochs() {
        var budget = ViewerAudioBudget()
        let old = budget.epoch
        for _ in 0..<ViewerAudioBudget.limit { XCTAssertEqual(budget.offer(), old) }
        XCTAssertNil(budget.offer())
        budget.reset()
        let new = budget.epoch
        XCTAssertEqual(budget.offer(), new)
        budget.release(old)
        XCTAssertEqual(budget.inFlight, 1)
        budget.release(new)
        XCTAssertEqual(budget.inFlight, 0)
    }

    func testAudioRemainsUnavailableWithoutNegotiationOrGrant() {
        let audio = ViewerAudio()
        audio.toggle()
        XCTAssertEqual(audio.status, .unavailable)
        audio.configure(channels: 1, sampleRate: 48_000)
        XCTAssertEqual(audio.status, .unavailable)
        audio.configure(channels: 2, sampleRate: 48_000)
        XCTAssertEqual(audio.status, .muted)
        audio.setGrant(false)
        audio.toggle()
        XCTAssertEqual(audio.status, .unavailable)
        audio.setGrant(true)
        XCTAssertEqual(audio.status, .muted)
        audio.stop()
        audio.drain()
    }

    func testHostAndPortForms() {
        XCTAssertEqual(ViewerAddress.normalize(" desktop.LOCAL "), "desktop.local:47800")
        XCTAssertEqual(ViewerAddress.normalize("192.168.1.20:12"), "192.168.1.20:12")
        XCTAssertEqual(ViewerAddress.normalize("[::1]"), "[::1]:47800")
        XCTAssertEqual(ViewerAddress.normalize("[fe80::1%en0]:49990"), "[fe80::1%en0]:49990")
        XCTAssertEqual(ViewerAddress.normalize("::1"), "[::1]:47800")
        for bad in ["", "http://host", "host:0", "host:65536", "host:+5", "[::1]garbage",
                    "[127.0.0.1]", "host name", "-host", "host:abc", "host\0"] {
            XCTAssertNil(ViewerAddress.normalize(bad), bad)
        }
    }

    func testCodecOfferMustMatchSDRDimensionsAndFrameRate() {
        func format(_ codec: String, _ color: String = "Sdr709", width: Int = 1280, height: Int = 720,
                    fps: Int = 30) -> ViewerFormat {
            .init(width: width, height: height, fps: fps, codec: codec, color: color,
                  audio_channels: 0, audio_sample_rate: 48_000)
        }
        XCTAssertTrue(format("H264").isSupported(as: .h264))
        XCTAssertTrue(format("Hevc").isSupported(as: .hevc))
        XCTAssertTrue(format("Hevc", width: 720, height: 1280).isSupported(as: .hevc))
        XCTAssertTrue(format("H264", width: 1920, height: 1080, fps: 60).isSupported(as: .h264))
        XCTAssertFalse(format("H264", width: 1920, height: 1440, fps: 60).isSupported(as: .h264))
        XCTAssertFalse(format("Hevc").isSupported(as: .h264))
        XCTAssertFalse(format("H264", "Hdr10").isSupported(as: .h264))
        XCTAssertFalse(format("Hevc", width: 1920, height: 1080).isSupported(as: .hevc))
        XCTAssertFalse(format("Hevc", fps: 60).isSupported(as: .hevc))
        XCTAssertFalse(format("Hevc", height: -1).isSupported(as: .hevc))
    }

    func testHEVCConfigurationRequiresMainEightBit420() {
        var main = Data(repeating: 0, count: 23)
        main[0] = 1; main[1] = 1; main[16] = 1
        XCTAssertTrue(VideoRenderer.acceptsHEVCConfiguration(main))
        XCTAssertFalse(VideoRenderer.acceptsHEVCConfiguration(Data(main.prefix(22))))
        var differentProfile = main; differentProfile[1] = 2
        var tenBit = main; tenBit[17] = 2
        var differentChroma = main; differentChroma[16] = 3
        XCTAssertFalse(VideoRenderer.acceptsHEVCConfiguration(differentProfile))
        XCTAssertFalse(VideoRenderer.acceptsHEVCConfiguration(tenBit))
        XCTAssertFalse(VideoRenderer.acceptsHEVCConfiguration(differentChroma))
    }

    func testChatUsesTheProtocolTextBoundsAndPreservesUnicode() throws {
        let text = "你好\n👩🏽‍💻"
        XCTAssertTrue(ViewerChatAction.accepts(text))
        XCTAssertTrue(ViewerChatAction.accepts(String(repeating: "🌍", count: 512)))
        XCTAssertFalse(ViewerChatAction.accepts(String(repeating: "🌍", count: 513)))
        XCTAssertFalse(ViewerChatAction.accepts("\n \t"))
        XCTAssertFalse(ViewerChatAction.accepts("Not\u{0085}plain"))
        let request = try JSONEncoder().encode(ViewerChatAction.post(text))
        XCTAssertEqual(try JSONDecoder().decode([String: String].self, from: request), ["Post": text])
    }

    func testViewportFitsWithoutStretchingAndKnowsNativePixelScale() {
        let pixels = CGSize(width: 1280, height: 720)
        let fit = ViewerViewportGeometry.fit(pixels, in: CGSize(width: 400, height: 800))
        XCTAssertEqual(fit, CGRect(x: 0, y: 287.5, width: 400, height: 225))
        XCTAssertEqual(ViewerViewportGeometry.actualPixelZoom(pixels: pixels, fitted: fit.size, screenScale: 2), 1.6)
        let rotated = ViewerViewportGeometry.fit(CGSize(width: 720, height: 1280), in: CGSize(width: 800, height: 400))
        XCTAssertEqual(rotated, CGRect(x: 287.5, y: 0, width: 225, height: 400))
        XCTAssertEqual(ViewerViewportGeometry.fit(pixels, in: .zero), .zero)
    }

    func testAnnexBWithMixedPrefixesAndEmulationPrevention() {
        let bytes: [UInt8] = [
            0, 0, 0, 1, 0x67, 0x42, 0, 0, 3, 1,
            0, 0, 1, 0x68, 0x01,
            0, 0, 0, 1, 0x65, 0x03
        ]
        XCTAssertEqual(bytes.withUnsafeBufferPointer { VideoRenderer.splitAnnexB($0).map(Array.init) }, [
            [0x67, 0x42, 0, 0, 3, 1], [0x68, 0x01], [0x65, 0x03]
        ])
    }
}

@MainActor
final class RemoteKeyboardTests: XCTestCase {
    func testEachChangeIsPassedOnAndEnterStartsAgain() {
        let keyboard = RemoteKeyboard()
        var typed: [[String]] = []
        keyboard.typed = { typed.append([$0, $1]) }
        for text in ["t", "teh", "the "] {
            keyboard.text = text
            keyboard.textViewDidChange(keyboard)
        }
        keyboard.text = "the \n"
        keyboard.textViewDidChange(keyboard)
        XCTAssertEqual(typed, [["", "t"], ["t", "teh"], ["teh", "the "], ["the ", "the \n"]])
        XCTAssertEqual(keyboard.text, "")
        keyboard.deleteBackward()
        XCTAssertEqual(typed.last, ["", "\u{8}"], "Backspace reaches text typed earlier")
    }

    func testAPencilsLeanIsATabletsTilt() {
        XCTAssertTrue(ViewerPen.tilt(altitude: .pi / 2, azimuth: 1) == (0, 0), "upright")
        XCTAssertTrue(ViewerPen.tilt(altitude: .pi / 4, azimuth: 0) == (45, 0), "its top to the right")
        XCTAssertTrue(ViewerPen.tilt(altitude: .pi / 4, azimuth: .pi / 2) == (0, 45), "its top towards the viewer")
        XCTAssertTrue(ViewerPen.tilt(altitude: 0, azimuth: .pi) == (-89, 0), "flat, to the left")
    }

    func testShortcutsHaveKeys() {
        XCTAssertEqual(["a", "C", "z", "1", "0"].map { evdevCode(for: Character($0)) }, [30, 46, 44, 2, 11])
        XCTAssertNil(evdevCode(for: Character("é")))
    }
}

@MainActor private final class FakeMouseLock: MouseLocking {
    var moved: ((CGFloat, CGFloat) -> Void)?
    var button: ((UInt8, Bool) -> Void)?
    var scrolled: ((CGFloat, CGFloat) -> Void)?
    var taken = false
    var held: Bool { taken }
    func take(in window: UIWindow) { taken = true }
    func letGo() { taken = false }
}

private final class FakePeer: ViewerPeer, @unchecked Sendable {
    let pairing = DispatchSemaphore(value: 0)
    let starting = DispatchSemaphore(value: 0)
    let releasePair = DispatchSemaphore(value: 0)
    let releaseStart = DispatchSemaphore(value: 0)
    let drained = DispatchSemaphore(value: 0)
    let paused: Bool
    private let lock = NSLock()
    private var ended: (reason: String, retry: Bool)?
    private var inventory: RemoteDisplayList?
    private var requests: [RemoteDisplayTarget?] = []
    private var requestedCodecs: [ViewerCodec] = []
    private var requestedPictureModes: [ViewerPictureMode] = []
    private var invalidHEVCOffer = false
    private var invalidMotionOffer = false
    private var rates: [UInt32] = []
    private var input: [ViewerInputEvent] = []
    private var disarms = 0
    private var currentGrant = ViewerGrant(view: true, control: true, audio: false)
    private var clipboardActions: [ViewerClipboardAction] = []
    private var clipboardGate: DispatchSemaphore?
    private var chatGate: DispatchSemaphore?
    private var chatActions: [ViewerChatAction] = []
    static let clipboardText = "你好 🌎\nSecond line"

    init(paused: Bool) { self.paused = paused }
    func pair(_ pin: String) throws -> Bool {
        pairing.signal()
        if paused { _ = releasePair.wait(timeout: .now() + 5) }
        return true
    }
    func displays() throws -> RemoteDisplayList {
        try lock.withLock {
            guard let inventory else { throw CoreError("No inventory") }
            return inventory
        }
    }
    func setInventory(_ inventory: RemoteDisplayList) { lock.withLock { self.inventory = inventory } }
    var targets: [RemoteDisplayTarget?] { lock.withLock { requests } }
    var codecs: [ViewerCodec] { lock.withLock { requestedCodecs } }
    var pictureModes: [ViewerPictureMode] { lock.withLock { requestedPictureModes } }
    func rejectOfferedHEVCFormat() { lock.withLock { invalidHEVCOffer = true } }
    func rejectOfferedMotionFormat() { lock.withLock { invalidMotionOffer = true } }
    var bitrates: [UInt32] { lock.withLock { rates } }
    func setBitrate(_ kbps: UInt32) { lock.withLock { rates.append(kbps) } }
    func armInput() -> Bool { true }
    var supportsText: Bool { true }
    func startTrackpad() throws { lock.withLock { pads += 1 } }
    private var pads = 0
    var trackpads: Int { lock.withLock { pads } }
    func pauseInput() { lock.withLock { disarms += 1 } }
    func sendInput(_ event: ViewerInputEvent) { lock.withLock { input.append(event) } }
    func clipboard(_ action: ViewerClipboardAction) throws -> String? {
        let gate = lock.withLock {
            clipboardActions.append(action)
            return clipboardGate
        }
        if let gate { _ = gate.wait(timeout: .now() + 5) }
        return action == .read ? Self.clipboardText : nil
    }
    func setClipboardGate(_ gate: DispatchSemaphore) { lock.withLock { clipboardGate = gate } }
    var clipboardRequests: [ViewerClipboardAction] { lock.withLock { clipboardActions } }
    func chat(_ action: ViewerChatAction, epoch: UInt64) throws -> ViewerChatReply {
        let gate = lock.withLock {
            chatActions.append(action)
            return chatGate
        }
        if let gate { _ = gate.wait(timeout: .now() + 5) }
        switch action {
        case .since: return .page([.init(id: 1, author: .host, text: "Fixture ready\nこんにちは")])
        case .post: return .posted
        }
    }
    func setChatGate(_ gate: DispatchSemaphore) { lock.withLock { chatGate = gate } }
    var chatRequests: [ViewerChatAction] { lock.withLock { chatActions } }
    var capturedInput: [ViewerInputEvent] { lock.withLock { input } }
    var pauseCount: Int { lock.withLock { disarms } }
    // More than one viewer (DESK-6)
    private var busyHost = false
    private var currentRoom: ViewerRoom?
    private var currentLock: String?
    var lockMessage: String? { lock.withLock { currentLock } }
    func setLock(_ message: String?) { lock.withLock { currentLock = message } }
    private var roomCalls: [String] = []
    func setBusy(_ busy: Bool) { lock.withLock { busyHost = busy } }
    func setRoom(_ room: ViewerRoom) { lock.withLock { currentRoom = room } }
    var roomRequests: [String] { lock.withLock { roomCalls } }
    private func roomCall(_ call: String) throws -> ViewerRoom {
        try lock.withLock {
            roomCalls.append(call)
            guard let currentRoom else { throw CoreError("No room") }
            return currentRoom
        }
    }
    func watch(_ media: ViewerMedia, quality: ViewerQuality, fullChroma: Bool) throws -> ViewerFormat {
        lock.withLock { roomCalls.append("watch") }
        let format = ViewerFormat(width: 1280, height: 720, fps: 30, codec: media.codec.rawValue,
                                  color: "Sdr709", audio_channels: 0, audio_sample_rate: 48_000)
        guard media.configure(format) else { throw CoreError("Unsupported test stream format") }
        media.installEpoch(9)
        return format
    }
    func followViewers() throws -> ViewerRoom { try roomCall("follow") }
    var viewers: ViewerRoom? { lock.withLock { currentRoom } }
    func askControl() throws -> ViewerRoom { try roomCall("ask") }
    func answer(_ id: UInt64, allow: Bool) throws -> ViewerRoom { try roomCall("answer \(id) \(allow)") }
    func giveControl(to id: UInt64) throws -> ViewerRoom { try roomCall("give \(id)") }
    func askToPlay() throws -> ViewerRoom { try roomCall("play") }
    func letPlay(_ id: UInt64, _ play: Bool) throws -> ViewerRoom { try roomCall("play \(id) \(play)") }

    func start(_ media: ViewerMedia, target: RemoteDisplayTarget?, quality: ViewerQuality) throws -> ViewerFormat {
        if lock.withLock({ busyHost }) { throw CoreError("host busy") }
        let invalid = lock.withLock {
            requests.append(target)
            requestedCodecs.append(media.codec)
            requestedPictureModes.append(media.pictureMode)
            return media.codec == .hevc && invalidHEVCOffer || media.pictureMode == .highMotion && invalidMotionOffer
        }
        starting.signal()
        if paused { _ = releaseStart.wait(timeout: .now() + 5) }
        let mode = media.pictureMode
        let format = ViewerFormat(width: mode.width, height: mode.height, fps: invalid ? 120 : mode.fps, codec: media.codec.rawValue,
                                  color: "Sdr709", audio_channels: 0, audio_sample_rate: 48_000)
        guard media.configure(format) else { throw CoreError("Unsupported test stream format") }
        media.installEpoch(UInt64(codecs.count))
        return format
    }
    func stop() { drained.signal() }
    func cancel() { releasePair.signal(); releaseStart.signal() }
    func requestKeyframe() {}
    var grant: ViewerGrant? { lock.withLock { currentGrant } }
    func setGrant(_ grant: ViewerGrant) { lock.withLock { currentGrant = grant } }
    func drop(_ reason: String, retryable: Bool) { lock.withLock { ended = (reason, retryable) } }
    var stopReason: String? { lock.withLock { ended?.reason } }
    var reconnectable: Bool { lock.withLock { ended?.retry ?? false } }
    var networkStats: ViewerNetworkStats? { nil }
    private var appList: [RemoteApp] = []
    private var appRequests: [String] = []
    func setApps(_ apps: [RemoteApp]) { lock.withLock { appList = apps } }
    var launchedApps: [String] { lock.withLock { appRequests } }
    private var settings: [String: GameSettings] = [:]
    func gameSettings(_ app: String) -> GameSettings { lock.withLock { settings[app] ?? GameSettings() } }
    func setGameSettings(_ app: String, _ new: GameSettings) throws { lock.withLock { settings[app] = new } }
    private var layouts: [String: TouchLayout] = [:]
    func touchLayout(_ app: String) -> TouchLayout { lock.withLock { layouts[app] ?? TouchLayout(controls: [.init(control: "a", x: -60, y: -60)]) } }
    var hostPointer: HostPointer?
    func pointer() -> HostPointer? { hostPointer }
    func pointerImage(_ id: UInt32) -> PointerImage? {
        PointerImage(id: id, rgba: Data(repeating: 255, count: 16), width: 2, height: 2, hotspot: .zero)
    }
    func setTouchLayout(_ app: String, _ layout: TouchLayout?) throws { lock.withLock { layouts[app] = layout } }
    func apps() throws -> [RemoteApp] { lock.withLock { appList } }
    static let png = Data(base64Encoded: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")!
    func artwork(_ id: String) -> Data? { id == "steam:620" ? Self.png : nil }
    private var keptGame: RemoteAppSession?
    func keep(_ game: RemoteAppSession?) { lock.withLock { keptGame = game } }
    func appSession(quit: String?) throws -> RemoteAppSession? {
        lock.withLock {
            if let quit, keptGame?.id == quit { keptGame = nil }
            return keptGame
        }
    }
    func start(_ media: ViewerMedia, app: String, quality: ViewerQuality) throws -> ViewerFormat {
        lock.withLock { appRequests.append(app) }
        return try start(media, target: nil, quality: quality)
    }
}

@MainActor
final class TrackpadTests: XCTestCase {
    func testFingersMoveClickScrollAndDrag() {
        var pad = TrackpadGesture()
        pad.began(count: 1, at: .zero, time: 0)
        XCTAssertNil(pad.moved(to: CGPoint(x: 3, y: 0), time: 0.02))
        XCTAssertEqual(pad.ended(time: 0.1), [.button(0, true), .button(0, false)])

        pad.began(count: 1, at: .zero, time: 1)
        pad.began(count: 2, at: CGPoint(x: 50, y: 0), time: 1.01)
        XCTAssertEqual(pad.ended(time: 1.1), [.button(1, true), .button(1, false)])

        pad.began(count: 1, at: .zero, time: 2)
        XCTAssertEqual(pad.moved(to: CGPoint(x: 10, y: 0), time: 3), .move(15, 0))
        XCTAssertEqual(pad.ended(time: 3.1), [])

        pad.began(count: 1, at: .zero, time: 4)
        pad.began(count: 2, at: .zero, time: 4)
        XCTAssertEqual(pad.moved(to: CGPoint(x: 0, y: 10), time: 4.1), .scroll(0, 60))
        pad.lifted(rest: CGPoint(x: 90, y: 90))
        XCTAssertEqual(pad.ended(time: 4.2), [])

        pad.began(count: 1, at: .zero, time: 5)
        XCTAssertEqual(pad.held(), .button(0, true))
        XCTAssertEqual(pad.moved(to: CGPoint(x: 2, y: 0), time: 6), .move(3, 0))
        XCTAssertEqual(pad.ended(time: 7), [.button(0, false)])
    }

    func testTheTrackpadNeedsNoPictureAndSaysWhyItEnded() async throws {
        let peer = FakePeer(paused: false)
        let host = try JSONDecoder().decode(SavedViewerHost.self,
            from: Data(#"{"fingerprint":"known","name":"TV","last_addr":"tv:47800"}"#.utf8))
        let extensions = Mutexed<[UInt16]>([])
        let backend = ViewerBackend(connect: { _, _, _ in
            (peer, .init(host_name: "TV", host_fingerprint: "known", paired: true, capabilities: .init(extensions: extensions.value)))
        }, makePIN: { "" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {})
        func settle(_ model: TrackpadModel, _ done: (TrackpadModel.State) -> Bool) async throws {
            for _ in 0..<200 where !done(model.state) { try await Task.sleep(for: .milliseconds(10)) }
        }
        let model = TrackpadModel(host: host, backend: backend)
        model.open()
        try await settle(model) { $0 != .connecting }
        guard case .ended = model.state else { return XCTFail("a host without it must say so") }
        XCTAssertEqual(peer.trackpads, 0)

        extensions.value = [17]
        model.open()
        try await settle(model) { $0 == .live }
        XCTAssertEqual(model.state, .live)
        XCTAssertEqual(peer.trackpads, 1)
        XCTAssertTrue(peer.codecs.isEmpty)
        model.send(.move(4, 5))
        model.type("é", replacing: "")
        model.key(29, down: true)
        model.type("c", replacing: "")
        XCTAssertEqual(peer.capturedInput, [.move(4, 5), .text("", "é"), .key(29, true), .key(46, true), .key(46, false)])
        peer.drop("The desktop ended the session.", retryable: false)
        try await settle(model) { $0 != .live }
        XCTAssertEqual(model.state, .ended("The desktop ended the session."))
        XCTAssertTrue(model.held.isEmpty)
    }
}

private final class Mutexed<T>: @unchecked Sendable {
    private let lock = NSLock()
    private var stored: T
    init(_ value: T) { stored = value }
    var value: T {
        get { lock.withLock { stored } }
        set { lock.withLock { stored = newValue } }
    }
}

@MainActor
final class ViewerSessionTests: XCTestCase {
    private func model(old: FakePeer, new: FakePeer) -> ViewerModel {
        ViewerModel(backend: .init(connect: { address, pin, _ in
            let isNew = address.hasPrefix("new:")
            if isNew && pin != "known" { throw CoreError("Expected a pinned route") }
            return (isNew ? new : old,
                    .init(host_name: isNew ? "New desktop" : "Old desktop", host_fingerprint: "known",
                          paired: isNew || address.hasPrefix("trusted:")))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
    }

    private func until(_ predicate: () -> Bool) async -> Bool {
        for _ in 0..<150 {
            if predicate() { return true }
            try? await Task.sleep(for: .milliseconds(20))
        }
        return false
    }

    func testCancelPendingPINThenConnectPinnedGeneration() async {
        let old = FakePeer(paused: true), new = FakePeer(paused: false)
        let model = model(old: old, new: new)
        model.connect(address: "old")
        let waiting = await until { old.pairing.wait(timeout: .now()) == .success }
        XCTAssertTrue(waiting)
        XCTAssertEqual(model.pin, "1024")
        model.disconnect()
        model.connect(address: "new", expected: "known")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        XCTAssertEqual(old.drained.wait(timeout: .now()), .success)
        XCTAssertEqual(model.host, "New desktop")
        XCTAssertTrue(model.pin.isEmpty)
        XCTAssertEqual(model.grant?.control, true) // The native path still never exposes input.
        model.disconnect()
    }

    func testDiagnosticsOmitThePendingPINHostAndRoute() async throws {
        let model = model(old: FakePeer(paused: true), new: FakePeer(paused: false))
        model.connect(address: "private-lab.local:48984")
        let waiting = await until { model.phase == .pairing }
        XCTAssertTrue(waiting)
        let json = ViewerDiagnostics(model).text
        let report = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any])
        XCTAssertEqual(report["state"] as? String, "waiting for host approval")
        XCTAssertNotNil(report["hardwareH264"])
        XCTAssertFalse(json.contains("private-lab"))
        XCTAssertFalse(json.contains("48984"))
        XCTAssertFalse(json.contains("1024"))
        XCTAssertFalse(json.contains("Old desktop"))
        XCTAssertFalse(json.contains("known"))
        model.disconnect()
    }

    func testCancelBlockedStartCannotPublishOldSurfaceOrFormat() async {
        let old = FakePeer(paused: true), new = FakePeer(paused: false)
        let model = model(old: old, new: new)
        model.connect(address: "trusted")
        let starting = await until { old.starting.wait(timeout: .now()) == .success }
        XCTAssertTrue(starting)
        let previous = model.media
        model.disconnect()
        XCTAssertFalse(previous?.isActive ?? true)
        XCTAssertNil(model.media)
        model.connect(address: "new", expected: "known")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        XCTAssertEqual(old.drained.wait(timeout: .now()), .success)
        XCTAssertFalse(model.media === previous)
        XCTAssertEqual(model.format?.width, 1280)
        model.disconnect()
    }

    func testTransportLossTriesOtherSavedRouteWithTheSamePin() async {
        let script = RecoveryFixture()
        let model = recoveryModel(script, delays: [.milliseconds(10), .milliseconds(10)])
        model.reload()
        let loaded = await until { !model.saved.isEmpty }
        XCTAssertTrue(loaded)
        model.connect(address: "studio.local", expected: "verified")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        script.first.drop("Network lost", retryable: true)
        let resumed = await until { model.phase == .viewing && script.dials.count == 3 }
        XCTAssertTrue(resumed)
        XCTAssertEqual(script.dials.map(\.route), ["studio.local:47800", "studio.local:47800", "192.0.2.5:47800"])
        XCTAssertEqual(script.dials.map(\.pin), ["verified", "verified", "verified"])
        XCTAssertTrue(model.pin.isEmpty)
        model.disconnect()
    }

    func testRejectsChangedIdentityAndDoesNotRetry() async {
        let script = RecoveryFixture(failure: .init(message: "Host identity changed", retryable: false))
        let model = recoveryModel(script, delays: [.milliseconds(10), .milliseconds(10)])
        model.connect(address: "studio.local", expected: "verified")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        script.first.drop("Network lost", retryable: true)
        let stopped = await until { model.phase == .hosts }
        XCTAssertTrue(stopped)
        XCTAssertEqual(model.issue, "Host identity changed")
        XCTAssertEqual(script.dials.count, 2)
        XCTAssertTrue(model.pin.isEmpty)
    }

    func testSwitchReplacesSurfaceAndRefreshesRemovedDisplay() async {
        let peer = FakePeer(paused: false)
        let left = RemoteDisplayList.Display(id: "left", name: "Portrait", width: 1080, height: 1920,
            pixel_width: 2160, pixel_height: 3840, x: -1080, y: 70, rotation: 90)
        let right = RemoteDisplayList.Display(id: "right", name: "Main", width: 1920, height: 1080,
            pixel_width: 1920, pixel_height: 1080, x: 0, y: 0, rotation: 0)
        let screens = RemoteDisplayList(displays: [left, right], default_id: "left", all: true, max_width: 1920, max_height: 1080)
        XCTAssertFalse(screens.containsCompositePoint(x: 0.8, y: 0.9))
        XCTAssertTrue(screens.containsCompositePoint(x: 0.2, y: 0.9))
        peer.setInventory(screens)
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true, capabilities: .init(extensions: [1])))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
        model.connect(address: "desktop.local")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        XCTAssertEqual(model.displayTarget, .display("left"))
        let old = model.media
        model.selectQuality(.economy)
        model.selectDisplay(.all)
        let joined = await until { model.phase == .viewing && model.displayTarget == .all }
        XCTAssertTrue(joined)
        XCTAssertEqual(peer.bitrates, [2500])
        XCTAssertFalse(old?.isActive ?? true)
        XCTAssertFalse(old === model.media)
        XCTAssertEqual(peer.drained.wait(timeout: .now()), .success)
        peer.setInventory(.init(displays: [right], default_id: "right", all: false, max_width: 1920, max_height: 1080))
        model.selectDisplay(.display("left"))
        let refreshed = await until { model.phase == .viewing && model.displayTarget == .display("right") }
        XCTAssertTrue(refreshed)
        XCTAssertEqual(peer.targets, [.display("left"), .all, .display("right")])
        XCTAssertEqual(model.displayList?.displays.map(\.id), ["right"])
        XCTAssertNotNil(model.pictureNotice)
        model.disconnect()
    }

    func testAppListLaunchesAnAppAndReturnsToTheDesktop() async {
        let peer = FakePeer(paused: false)
        let portal = RemoteApp(id: "steam:620", name: "Portal 2")
        peer.setApps([portal])
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true, capabilities: .init(extensions: [12])))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
        model.connect(address: "desktop.local")
        let listed = await until { model.phase == .viewing && model.apps == [portal] && model.artwork[portal.id] != nil }
        XCTAssertTrue(listed)
        XCTAssertNil(Image(artwork: Data("<html>".utf8)))
        XCTAssertNil(model.runningApp)
        model.launch(portal)
        let launched = await until { model.phase == .viewing && model.runningApp == portal.id }
        XCTAssertTrue(launched)
        model.launch(nil)
        let back = await until { model.phase == .viewing && model.runningApp == nil }
        XCTAssertTrue(back)
        model.launch(RemoteApp(id: "steam:1", name: "Not offered"))
        XCTAssertEqual(peer.launchedApps, [portal.id])
        XCTAssertEqual(model.apps, [portal])
        model.disconnect()
        XCTAssertTrue(model.apps.isEmpty)
        XCTAssertTrue(model.artwork.isEmpty)
    }

    /// GAME-12: a game streams with its own settings, and the desktop gets this device's back.
    func testAGamesSettingsLastAsLongAsTheGame() async throws {
        let peer = FakePeer(paused: false)
        let game = RemoteApp(id: "steam:620", name: "Portal 2"), other = RemoteApp(id: "steam:1", name: "Other")
        peer.setApps([game, other])
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true, capabilities: .init(extensions: [12], codecs: ["H264", "Hevc"])))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}), localHEVC: true, localHighMotion: true)
        model.connect(address: "desktop.local")
        let listed = await until { model.phase == .viewing && model.apps.count == 2 }
        XCTAssertTrue(listed)
        let choices = try XCTUnwrap(model.gameChoices)
        var settings = GameSettings()
        settings.size = choices.pictures.last?.size
        settings.fps = choices.pictures.last?.fps
        settings.bitrate_kbps = Int(ViewerQuality.sharp.bitrate)
        settings.pads = "buttons"
        XCTAssertNil(choices.save(game.id, settings))
        XCTAssertEqual(GameSettings(json: settings.json), settings)
        model.launch(game)
        let playing = await until { model.phase == .viewing && model.runningApp == game.id }
        XCTAssertTrue(playing)
        XCTAssertEqual(model.pictureMode, .highMotion)
        XCTAssertEqual(model.quality, .sharp)
        settings = GameSettings()
        settings.codec = "Hevc"
        XCTAssertNil(choices.save(other.id, settings))
        model.launch(other)
        let changed = await until { model.phase == .viewing && model.runningApp == other.id }
        XCTAssertTrue(changed)
        XCTAssertEqual(model.codec, .hevc)
        XCTAssertEqual(model.pictureMode, .standard)
        XCTAssertEqual(model.quality, .balanced)
        model.launch(nil)
        let back = await until { model.phase == .viewing && model.runningApp == nil }
        XCTAssertTrue(back)
        XCTAssertEqual(model.codec, .h264)
        model.disconnect()
    }

    private func motionModel(_ peer: FakePeer) -> ViewerModel {
        ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Motion host", host_fingerprint: "verified", paired: true,
                         capabilities: .init(extensions: [], keyboard_mouse: true, codecs: ["H264"])))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}),
                    localHighMotion: true)
    }

    func testHighMotionIsAnExplicitRestartAndQualityStillUpdatesLive() async {
        let peer = FakePeer(paused: false)
        let model = motionModel(peer)
        model.setForeground(true)
        model.connect(address: "desktop.local")
        let normal = await until { model.phase == .viewing }
        XCTAssertTrue(normal)
        XCTAssertEqual(peer.pictureModes, [.standard])
        XCTAssertEqual(model.format?.fps, 30)
        model.toggleControl()
        XCTAssertTrue(model.controlArmed)
        model.selectPictureMode(.highMotion)
        let high = await until { model.phase == .viewing && model.format?.fps == 60 }
        XCTAssertTrue(high)
        XCTAssertFalse(model.controlArmed)
        XCTAssertFalse(model.controlAvailable, "No high-motion picture has reached the renderer yet")
        XCTAssertEqual(model.format?.width, 1920)
        XCTAssertEqual(model.requestedBitrate, 12000)
        model.selectQuality(.economy)
        let changed = await until { peer.bitrates == [5000] }
        XCTAssertTrue(changed)
        XCTAssertEqual(peer.pictureModes, [.standard, .highMotion])
        model.disconnect()
        XCTAssertEqual(model.pictureMode, .standard)
    }

    func testRejectedHighMotionFallsBackOnceOnTheCurrentPeer() async {
        let peer = FakePeer(paused: false)
        peer.rejectOfferedMotionFormat()
        let model = motionModel(peer)
        model.setForeground(true)
        model.connect(address: "desktop.local")
        let normal = await until { model.phase == .viewing }
        XCTAssertTrue(normal)
        model.selectPictureMode(.highMotion)
        let fallback = await until { model.phase == .viewing && model.motionNotice != nil }
        XCTAssertTrue(fallback)
        XCTAssertEqual(peer.pictureModes, [.standard, .highMotion, .standard])
        XCTAssertEqual(model.pictureMode, .standard)
        XCTAssertEqual(model.format?.fps, 30)
        XCTAssertFalse(model.controlArmed)
        XCTAssertTrue(model.pin.isEmpty)
        model.disconnect()
    }

    func testControlRequiresExplicitActionAndPausesOnSceneLoss() async {
        let peer = FakePeer(paused: false)
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                         capabilities: .init(extensions: [], keyboard_mouse: true)))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
        model.setForeground(true)
        model.connect(address: "desktop.local")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        XCTAssertTrue(model.controlAvailable)
        model.selectInputMode(.directTouch)
        XCTAssertEqual(model.inputMode, .trackpad)
        model.shortcut(1)
        XCTAssertTrue(peer.capturedInput.isEmpty)
        model.toggleControl()
        XCTAssertTrue(model.controlArmed)
        model.key(42, down: true)
        model.key(42, down: true)
        XCTAssertEqual(peer.capturedInput, [.key(42, true)])
        model.setForeground(false)
        XCTAssertFalse(model.controlArmed)
        XCTAssertTrue(model.heldKeys.isEmpty)
        XCTAssertEqual(peer.pauseCount, 1)
        model.setForeground(true)
        model.shortcut(1)
        XCTAssertEqual(peer.capturedInput, [.key(42, true)])
        model.disconnect()
    }

    /// The host's pointer is drawn over the picture, and a game that takes it takes this device's (GAME-7).
    func testAGameTakesTheMouseUntilItsPointerShows() async {
        let peer = FakePeer(paused: false)
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                         capabilities: .init(extensions: [], keyboard_mouse: true)))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
        model.setForeground(true)
        model.connect(address: "desktop.local")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        let mouse = FakeMouseLock()
        let view = ViewerViewport(video: VideoView(), mouse: mouse)
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 640, height: 360))
        window.addSubview(view)
        view.frame = window.bounds
        view.setPicture(pixels: CGSize(width: 1280, height: 720), zoom: .init(mode: .fit))
        view.setControl(model)
        view.layoutIfNeeded()
        var host = HostPointer(x: 320, y: 180, source: CGSize(width: 1280, height: 720), shapeID: 7, visible: true, captured: false)
        peer.hostPointer = host
        view.followPointer()
        XCTAssertEqual(view.drawnPointer, CGRect(x: 160, y: 90, width: 1, height: 1))

        (host.visible, host.captured) = (false, true)
        peer.hostPointer = host
        view.followPointer()
        XCTAssertFalse(view.taken, "Only while this device controls")
        XCTAssertNil(view.drawnPointer)
        model.toggleControl()
        view.setControl(model)
        view.followPointer()
        XCTAssertTrue(view.taken && mouse.taken)
        mouse.moved?(1.6, -2)
        mouse.moved?(0.6, 0)
        mouse.button?(0, true)
        mouse.button?(0, false)
        XCTAssertEqual(peer.capturedInput, [.move(1, -2), .move(1, 0), .button(0, true), .button(0, false)])

        (host.visible, host.captured) = (true, false)
        peer.hostPointer = host
        view.followPointer()
        XCTAssertFalse(view.taken || mouse.taken)
        XCTAssertEqual(view.drawnPointer, CGRect(x: 160, y: 90, width: 1, height: 1))
        view.removeFromSuperview()
        model.disconnect()
    }

    func testTouchRequiresNegotiationSelectionAndExplicitControl() async {
        let peer = FakePeer(paused: false)
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                         capabilities: .init(extensions: [], keyboard_mouse: true, touch: true)))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
        model.setForeground(true)
        model.connect(address: "desktop.local")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        let center = CGPoint(x: 0.5, y: 0.5)
        model.selectInputMode(.directTouch)
        XCTAssertFalse(model.touch(0, .down, at: center))
        model.toggleControl()
        XCTAssertFalse(model.touch(0, .down, at: CGPoint(x: -0.1, y: 0.5)))
        XCTAssertTrue(model.touch(0, .down, at: center))
        model.selectInputMode(.trackpad)
        XCTAssertEqual(model.inputMode, .directTouch)
        model.pauseControl()
        XCTAssertFalse(model.touch(0, .move, at: center))
        XCTAssertEqual(peer.capturedInput, [.touch(0, .down, 32768, 32768)])
        XCTAssertEqual(peer.pauseCount, 1)
        model.disconnect()
    }

    func testFailedHEVCStartupRenegotiatesH264ExactlyOnceOnSamePeer() async {
        for invalidOffer in [false, true] {
            let peer = FakePeer(paused: false)
            if invalidOffer { peer.rejectOfferedHEVCFormat() }
            let model = ViewerModel(backend: .init(connect: { _, _, _ in
                (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                             capabilities: .init(extensions: [], keyboard_mouse: true, codecs: ["H264", "Hevc"])))
            }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}),
                                    localHEVC: true, hevcStartupNS: 100_000_000)
            model.setForeground(true)
            model.connect(address: "desktop.local")
            let viewing = await until { model.phase == .viewing }
            XCTAssertTrue(viewing)
            XCTAssertTrue(model.canChooseHEVC)
            model.toggleControl()
            XCTAssertTrue(model.controlArmed)
            let initial = model.media
            model.selectCodec(.hevc)
            XCTAssertFalse(model.controlArmed)
            let fellBack = await until { model.phase == .viewing && model.codecNotice != nil }
            XCTAssertTrue(fellBack)
            XCTAssertEqual(model.format?.codec, "H264")
            XCTAssertEqual(peer.codecs, [.h264, .hevc, .h264])
            XCTAssertFalse(model.controlArmed)
            XCTAssertFalse(initial?.isActive ?? true)
            XCTAssertEqual(peer.pauseCount, 1)
            model.disconnect()
        }
    }

    func testHEVCRequiresBothLocalSupportAndBothHostCodecs() async {
        for (local, codecs) in [(false, ["H264", "Hevc"]), (true, ["H264"]), (true, ["Hevc"])] {
            let peer = FakePeer(paused: false)
            let model = ViewerModel(backend: .init(connect: { _, _, _ in
                (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                             capabilities: .init(extensions: [], codecs: codecs)))
            }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}), localHEVC: local)
            model.setForeground(true)
            model.connect(address: "desktop.local")
            let viewing = await until { model.phase == .viewing }
            XCTAssertTrue(viewing)
            XCTAssertFalse(model.canChooseHEVC)
            model.selectCodec(.hevc)
            XCTAssertEqual(peer.codecs, [.h264])
            model.disconnect()
        }
    }

    /// Sharp text (DESK-5): offered only when this iPad decodes 4:4:4 and the host encodes it.
    func testSharpTextRequiresLocalDecodeAndTheHostsFullChroma() async {
        for (local, extensions) in [(false, [UInt16(8)]), (true, []), (true, [8])] {
            let peer = FakePeer(paused: false)
            let model = ViewerModel(backend: .init(connect: { _, _, _ in
                (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                             capabilities: .init(extensions: extensions, codecs: ["H264"])))
            }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}), localSharp: local)
            model.setForeground(true)
            model.connect(address: "desktop.local")
            let viewing = await until { model.phase == .viewing }
            XCTAssertTrue(viewing)
            let offered = local && extensions == [8]
            XCTAssertEqual(model.canChooseSharp, offered)
            model.selectCodec(.sharp)
            if offered {
                let restarted = await until { peer.codecs.count == 2 }
                XCTAssertTrue(restarted)
                XCTAssertEqual(peer.codecs, [.h264, .sharp])
            } else {
                XCTAssertEqual(peer.codecs, [.h264])
            }
            model.disconnect()
        }
    }

    private static func room(_ json: String) -> ViewerRoom {
        try! JSONDecoder().decode(ViewerRoom.self, from: Data(json.utf8))
    }

    /// DESK-6: another viewer has the desktop, so this one asks to watch, sees the room, and asks
    /// for control; a viewer in control follows the room and answers an ask.
    func testABusyDesktopIsWatchedAndControlIsAskedFor() async {
        let peer = FakePeer(paused: false)
        peer.setBusy(true)
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                         capabilities: .init(extensions: [24], codecs: ["H264"])))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
        model.setForeground(true)
        model.connect(address: "desktop.local")
        let busy = await until { model.phase == .busy }
        XCTAssertTrue(busy)
        XCTAssertNil(model.media)
        peer.setRoom(Self.room(#"{"viewers":[{"id":1,"name":"Desk","control":true,"you":false},{"id":2,"name":"iPad","control":false,"you":true}],"asking":[],"waiting":false}"#))
        model.askToWatch()
        let watching = await until { model.phase == .viewing && model.room != nil }
        XCTAssertTrue(watching)
        XCTAssertEqual(model.format?.width, 1280)
        XCTAssertEqual(model.room?.inControl, false)
        model.askControl()
        let asked = await until { peer.roomRequests.contains("ask") }
        XCTAssertTrue(asked)
        XCTAssertEqual(peer.roomRequests.first, "watch")
        model.disconnect()

        let controller = FakePeer(paused: false)
        controller.setRoom(Self.room(#"{"viewers":[{"id":1,"name":"iPad","control":true,"you":true}],"asking":[{"id":5,"name":"Phone","control":false}],"waiting":false}"#))
        let owner = ViewerModel(backend: .init(connect: { _, _, _ in
            (controller, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                               capabilities: .init(extensions: [24], codecs: ["H264"])))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
        owner.setForeground(true)
        owner.connect(address: "desktop.local")
        let following = await until { owner.room?.asking.count == 1 }
        XCTAssertTrue(following)
        XCTAssertEqual(controller.roomRequests.first, "follow")
        controller.setLock("The PC is locked.")
        let locked = await until { owner.lockMessage == "The PC is locked." }
        XCTAssertTrue(locked)
        controller.setLock(nil)
        let opened = await until { owner.lockMessage == nil }
        XCTAssertTrue(opened)
        owner.answer(owner.room!.asking[0], allow: false)
        let answered = await until { controller.roomRequests.contains("answer 5 false") }
        XCTAssertTrue(answered)
        owner.disconnect()
    }

    /// GAME-10: whatever this device's microphone records goes to the host as mono at 48 kHz, all of it.
    func testMicrophoneSoundBecomesMonoAt48kHz() throws {
        let from = try XCTUnwrap(AVAudioFormat(standardFormatWithSampleRate: 44_100, channels: 2))
        let to = try XCTUnwrap(AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48_000, channels: 1, interleaved: false))
        let converter = try XCTUnwrap(AVAudioConverter(from: from, to: to))
        converter.downmix = true
        var heard: [Float] = []
        for piece in 0..<100 {
            let sound = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: from, frameCapacity: 441))
            sound.frameLength = 441
            for channel in 0..<2 {
                for i in 0..<441 { sound.floatChannelData![channel][i] = 0.5 * sin(2 * .pi * 440 * Float(piece * 441 + i) / 44_100) }
            }
            MicrophoneCapture.convert(sound, with: converter, to: to) { heard.append(contentsOf: $0) }
        }
        XCTAssertEqual(Double(heard.count), 48_000, accuracy: 480)
        XCTAssertEqual(heard.dropFirst(4800).map(abs).max() ?? 0, 0.5, accuracy: 0.05)
    }

    /// GAME-13: a watcher let in to play sends its controllers without taking control, and stops
    /// when the viewer in control says so.
    func testAWatcherLetInPlaysAlong() async {
        let peer = FakePeer(paused: false)
        let room = { (you: Bool) in Self.room(#"{"viewers":[{"id":1,"name":"Desk","control":true,"you":false,"playing":false,"asks_to_play":false},{"id":2,"name":"iPad","control":false,"you":true,"playing":\#(you),"asks_to_play":false}],"asking":[],"waiting":false,"play":{"you":\#(you),"waiting":false,"allowed":true}}"#) }
        peer.setRoom(room(false))
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                         capabilities: .init(extensions: [24, 28], gamepad: true, codecs: ["H264"])))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
        model.setForeground(true)
        model.connect(address: "desktop.local")
        let watching = await until { model.phase == .viewing && model.room != nil }
        XCTAssertTrue(watching)
        XCTAssertFalse(model.playsAlong)
        model.askToPlay()
        let asked = await until { peer.roomRequests.contains("play") }
        XCTAssertTrue(asked)
        peer.setRoom(room(true))
        let playing = await until { model.playsAlong }
        XCTAssertTrue(playing)
        XCTAssertFalse(model.controlArmed)
        model.setForeground(false)
        XCTAssertFalse(model.playsAlong)
        model.setForeground(true)
        XCTAssertTrue(model.playsAlong)
        peer.setRoom(room(false))
        let stopped = await until { !model.playsAlong }
        XCTAssertTrue(stopped)
        model.disconnect()
    }

    /// A Sharp text stream that shows no picture falls back to H.264 once, on the same peer.
    func testFailedSharpTextStartupFallsBackToH264OnSamePeer() async {
        let peer = FakePeer(paused: false)
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                         capabilities: .init(extensions: [8], keyboard_mouse: true, codecs: ["H264"])))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}),
                                hevcStartupNS: 100_000_000, localSharp: true)
        model.setForeground(true)
        model.connect(address: "desktop.local")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        model.selectCodec(.sharp)
        let fellBack = await until { model.phase == .viewing && model.codecNotice != nil }
        XCTAssertTrue(fellBack)
        XCTAssertEqual(model.codec, .h264)
        XCTAssertEqual(model.format?.codec, "H264")
        XCTAssertEqual(peer.codecs, [.h264, .sharp, .h264])
        model.disconnect()
    }

    func testClipboardIsExplicitDirectionalAndDropsARevokedRead() async {
        let peer = FakePeer(paused: false)
        peer.setGrant(.init(view: true, control: false, audio: false, clipboard_read: true, clipboard_write: false))
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                         capabilities: .init(extensions: [2])))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
        model.setForeground(true)
        model.connect(address: "desktop.local")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        XCTAssertTrue(model.clipboardReadable)
        XCTAssertFalse(model.clipboardWritable)
        model.pasteToDesktop(["Not granted"])
        XCTAssertTrue(peer.clipboardRequests.isEmpty)
        var copied: [String] = []
        model.exchangeClipboard(.read) { copied.append($0) }
        let received = await until { !model.clipboardBusy }
        XCTAssertTrue(received)
        XCTAssertEqual(copied, [FakePeer.clipboardText])
        let gate = DispatchSemaphore(value: 0)
        peer.setClipboardGate(gate)
        model.exchangeClipboard(.read) { copied.append($0) }
        let active = await until { peer.clipboardRequests == [.read, .read] }
        XCTAssertTrue(active)
        peer.setGrant(.init(view: true, control: false, audio: false))
        let revoked = await until { !model.clipboardReadable }
        XCTAssertTrue(revoked)
        gate.signal()
        XCTAssertFalse(model.clipboardBusy)
        model.disconnect()
        let done = await until { peer.drained.wait(timeout: .now()) == .success }
        XCTAssertTrue(done)
        XCTAssertEqual(copied, [FakePeer.clipboardText])
    }

    func testGuestChatIsIndependentOfControlAndDropsAnObsoleteReply() async {
        let peer = FakePeer(paused: false)
        peer.setGrant(.init(view: true, control: false, audio: false, chat: true))
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true,
                         capabilities: .init(extensions: [3], keyboard_mouse: true)))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
        model.setForeground(true)
        model.connect(address: "desktop.local")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        XCTAssertTrue(model.chatAvailable)
        XCTAssertFalse(model.controlAvailable)
        XCTAssertEqual(peer.chatRequests, [])
        let invalid = await model.exchangeChat(.post(" \n "))
        XCTAssertEqual(invalid, .invalidText)
        XCTAssertEqual(peer.chatRequests, [])
        let page = await model.exchangeChat(.since(0))
        XCTAssertEqual(page, .page([.init(id: 1, author: .host, text: "Fixture ready\nこんにちは")]))
        let gate = DispatchSemaphore(value: 0)
        peer.setChatGate(gate)
        let pending = Task { await model.exchangeChat(.since(1)) }
        let inFlight = await until { peer.chatRequests == [.since(0), .since(1)] }
        XCTAssertTrue(inFlight)
        model.disconnect()
        gate.signal()
        let stale = await pending.value
        XCTAssertNil(stale)
        XCTAssertFalse(model.chatAvailable)
        XCTAssertTrue(peer.capturedInput.isEmpty)
    }

    func testDroppedViewerReturnsOnlyToAKeptGame() async {
        let portal = RemoteApp(id: "steam:620", name: "Portal 2")
        for kept in [true, false] {
            let script = RecoveryFixture(failure: nil, extensions: [12, 21])
            script.first.setApps([portal])
            script.last.setApps([portal])
            if kept { script.last.keep(.init(id: portal.id, name: portal.name, live: false, keep_seconds: 290)) }
            let model = recoveryModel(script, delays: [.milliseconds(10)])
            model.connect(address: "studio.local", expected: "verified")
            let listed = await until { model.phase == .viewing && model.apps == [portal] }
            XCTAssertTrue(listed)
            model.launch(portal)
            let playing = await until { model.phase == .viewing && model.runningApp == portal.id }
            XCTAssertTrue(playing)
            script.first.drop("Network lost", retryable: true)
            let back = await until { script.dials.count == 2 && model.phase == .viewing }
            XCTAssertTrue(back)
            XCTAssertEqual(model.runningApp, kept ? portal.id : nil, "kept: \(kept)")
            // Never relaunched: only a kept game is started again.
            XCTAssertEqual(script.last.launchedApps, kept ? [portal.id] : [])
            model.disconnect()
        }
    }

    func testQuitAndSwitchGames() async {
        let portal = RemoteApp(id: "steam:620", name: "Portal 2"), other = RemoteApp(id: "steam:10", name: "Other")
        let peer = FakePeer(paused: false)
        peer.setApps([portal, other])
        peer.keep(.init(id: portal.id, name: portal.name, live: false, keep_seconds: 200))
        let model = ViewerModel(backend: .init(connect: { _, _, _ in
            (peer, .init(host_name: "Desktop", host_fingerprint: "verified", paired: true, capabilities: .init(extensions: [12, 21])))
        }, makePIN: { "1024" }, saved: { [] }, edit: { _, _, _ in }, forget: { _ in }, reset: {}))
        model.connect(address: "desktop.local")
        let kept = await until { model.phase == .viewing && model.hostGame?.id == portal.id }
        XCTAssertTrue(kept)
        model.launch(portal)
        let resumed = await until { model.runningApp == portal.id }
        XCTAssertTrue(resumed)
        // Quitting the game on screen brings the desktop back, then quits it.
        model.quitGame()
        let quit = await until { model.hostGame == nil && model.runningApp == nil && model.phase == .viewing }
        XCTAssertTrue(quit)
        XCTAssertNil(try? peer.appSession(quit: nil))
        model.disconnect()
    }

    func testInactiveSceneCancelsPendingRecovery() async {
        let script = RecoveryFixture()
        let model = recoveryModel(script, delays: [.milliseconds(500)])
        model.connect(address: "studio.local", expected: "verified")
        let viewing = await until { model.phase == .viewing }
        XCTAssertTrue(viewing)
        script.first.drop("Network lost", retryable: true)
        let pending = await until { model.phase == .reconnecting }
        XCTAssertTrue(pending)
        model.setForeground(false)
        try? await Task.sleep(for: .milliseconds(550))
        XCTAssertEqual(model.phase, .hosts)
        XCTAssertEqual(script.dials.count, 1)
    }

    func testRejectionAndRetryExhaustionRemainViewOnly() async {
        let guest = RecoveryFixture(secondPaired: false, failure: nil)
        let guestModel = recoveryModel(guest, delays: [.milliseconds(10), .milliseconds(10)])
        guestModel.connect(address: "studio.local", expected: "verified")
        let viewing = await until { guestModel.phase == .viewing }
        XCTAssertTrue(viewing)
        guest.first.drop("Network lost", retryable: true)
        let denied = await until { guestModel.phase == .hosts }
        XCTAssertTrue(denied)
        XCTAssertTrue(guestModel.pin.isEmpty)
        XCTAssertEqual(guest.last.pairing.wait(timeout: .now()), .timedOut)
        XCTAssertEqual(guest.dials.count, 2)

        let offline = RecoveryFixture(alwaysFails: true)
        let offlineModel = recoveryModel(offline, delays: [.milliseconds(10), .milliseconds(10)])
        offlineModel.connect(address: "studio.local", expected: "verified")
        let online = await until { offlineModel.phase == .viewing }
        XCTAssertTrue(online)
        offline.first.drop("Network lost", retryable: true)
        let exhausted = await until { offlineModel.phase == .hosts }
        XCTAssertTrue(exhausted)
        XCTAssertEqual(offline.dials.count, 3)
        XCTAssertEqual(offlineModel.issue, "The connection stayed offline. Try connecting again.")
    }

    private func recoveryModel(_ script: RecoveryFixture, delays: [Duration]) -> ViewerModel {
        let model = ViewerModel(backend: .init(connect: { route, pin, _ in try script.connect(route, pin) }, makePIN: { "1024" },
            saved: { [.init(fingerprint: "verified", name: "Studio", last_addr: "192.0.2.5:47800",
                            display_name: nil, preferred_addr: "studio.local:47800", last_used: nil)] },
            edit: { _, _, _ in }, forget: { _ in }, reset: {}), retryDelays: delays)
        model.setForeground(true)
        return model
    }
}

private final class RecoveryFixture: @unchecked Sendable {
    let first = FakePeer(paused: false)
    let last = FakePeer(paused: false)
    private let failure: ViewerConnectFailure?
    private let secondPaired: Bool
    private let alwaysFails: Bool
    private let lock = NSLock()
    private var calls: [(route: String, pin: String?)] = []
    var dials: [(route: String, pin: String?)] { lock.withLock { calls } }

    private let extensions: [UInt16]

    init(secondPaired: Bool = true,
         failure: ViewerConnectFailure? = .init(message: "Timed out", retryable: true),
         alwaysFails: Bool = false, extensions: [UInt16] = []) {
        self.secondPaired = secondPaired
        self.failure = failure
        self.alwaysFails = alwaysFails
        self.extensions = extensions
    }

    func connect(_ route: String, _ pin: String?) throws -> (any ViewerPeer, ViewerWelcome) {
        let count = lock.withLock { calls.append((route, pin)); return calls.count }
        if count > 1, (count == 2 || alwaysFails), let failure { throw failure }
        return (count == 1 ? first : last,
                .init(host_name: "Studio", host_fingerprint: "verified", paired: count == 1 || secondPaired,
                      capabilities: extensions.isEmpty ? nil : .init(extensions: extensions)))
    }
}
