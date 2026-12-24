import AppKit
import Foundation
import SwiftUI
import VideoToolbox

@MainActor
final class ViewerModel: ObservableObject {
    /// `busy`: another viewer has the host, and this Mac may ask to watch; `asking`: it asked (DESK-6)
    enum Phase: Equatable { case idle, connecting, reconnecting, pairing, starting, busy, asking, viewing }
    enum VirtualResolution: String, CaseIterable, Identifiable {
        /// The stream view's own size, followed as the window changes (DESK-2)
        case window = "Fit this window"
        case hd = "1280 × 720", fullHD = "1920 × 1080", quadHD = "2560 × 1440"
        /// A monitor for each of this Mac's screens, each in a window on its screen (DESK-7)
        case screens = "A monitor for each of my screens"
        var id: Self { self }
        var dimensions: (Int, Int) { switch self {
        case .window, .fullHD, .screens: (1920, 1080)
        case .hd: (1280, 720)
        case .quadHD: (2560, 1440)
        } }
    }

    @Published var address = ""
    @Published var codec: Codec = .h264
    @Published var virtualDisplay = false
    /// A KDE host's own monitors go dark (DESK-8), when the desktop has a virtual display.
    @Published var privacy = PrivacyScreen.off
    @Published var virtualResolution: VirtualResolution = .window
    @Published private(set) var phase: Phase = .idle
    @Published private(set) var hosts: [HostEntry] = []
    @Published private(set) var scanning = false
    @Published private(set) var pin: String?
    @Published private(set) var info: StreamInfo?
    @Published private(set) var hostName: String?
    @Published private(set) var error: String?
    /// What came of waking a saved host (REACH-1), or of testing the network to it (REACH-4)
    @Published private(set) var hostNote: String?
    @Published private(set) var stats = LinkStats()
    @Published private(set) var media: DesktopMedia?
    @Published private(set) var access: AccessFlags?
    @Published private(set) var backoffSeconds = 0
    @Published var control = false {
        didSet {
            if !control {
                input.release()
                focused = false
                controllers.stop()
                playAlong()
            }
            else if let peer, phase == .viewing, access?.control != false { controllers.start(peer) }
        }
    }
    @Published var focused = false
    @Published var actualPixels = false
    @Published private(set) var displayList: RemoteDisplayList?
    @Published private(set) var target: RemoteDisplayTarget?
    /// The stream being saved on this Mac, and what the last recording saved (DESK-15)
    @Published private(set) var recording: RecordingStatus?
    @Published private(set) var recordingNote: String?
    private var recordingTimer: Timer?
    /// This device's microphone is on for the PC (GAME-10)
    @Published private(set) var microphoneOn = false
    @Published private(set) var microphoneBusy = false
    private var microphone: MicrophoneCapture?
    private var microphoneTimer: Timer?
    /// This Mac's screens and their tiles, while the stream shows all of them (DESK-7)
    @Published private(set) var spread: ScreenSpread?
    /// The screens the next stream asks for, set with its request
    private var plannedSpread: ScreenSpread?
    private var screenWindows: ScreenWindows?
    /// Where the video view gets the host's pointer, for streams this Mac draws it on
    var pointerSource: PointerSource? { info?.cursor_metadata == true ? peer : nil }
    @Published private(set) var quality: UInt32 = 20_000
    /// How frames that arrive unevenly show (GAME-8)
    @Published var pacing = FramePacing.kept { didSet { FramePacing.kept = pacing; peer?.setPacing(pacing) } }
    @Published var muted = false { didSet { if phase == .viewing { media?.setMuted(muted) } } }
    /// The host's apps, when this Mac may start them, and the one on screen (nil: the desktop).
    @Published private(set) var apps: [RemoteApp] = []
    /// The game the host keeps running (GAME-2), as last asked.
    @Published private(set) var hostGame: RemoteAppSession?
    /// Pictures for `apps`, as the host sends them.
    @Published private(set) var artwork: [String: Image] = [:]
    @Published private(set) var runningApp: String?
    @Published private(set) var clipboardBusy = false
    @Published private(set) var clipboardMessage: String?
    /// Who else is in the stream, and who asks (DESK-6)
    @Published private(set) var room: ViewerRoom?
    @Published private(set) var roomMessage: String?
    /// While the PC is locked: that the picture is paused, or that its password may be typed
    @Published private(set) var lockMessage: String?

    let input = RemoteInput()
    /// Files to and from the host, kept through a reconnect (DESK-4)
    let files = ViewerFileTransfers()
    /// The Mac's controllers, forwarded while this Mac controls the host
    let controllers = ControllerInput()
    let canHEVC = VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC)
    /// Sharp text: this Mac decodes H.264 4:4:4 (DESK-5).
    let canSharp = FullChroma.decodes
    private let work = DispatchQueue(label: "dev.streetlight.connection", qos: .userInitiated)
    private var generation = UUID()
    private var peer: CorePeer?
    private var discovered: [HostEntry] = []
    private var aliases: [String: String] = [:]
    private var draining = 0
    private var currentFingerprint: String?
    private var retry: Retry?
    private var retryJob: DispatchWorkItem?
    private var capabilities: DesktopCapabilities?
    private var epoch: UInt64 = 0
    /// The stream view's size in pixels, and the resize waiting for it to hold
    private var viewPixels: (Int, Int)?
    private var resizeJob: DispatchWorkItem?
    /// Clipboard and chat requests, so they never wait behind a stream starting or stopping.
    private let exchanges = DispatchQueue(label: "dev.streetlight.exchanges", qos: .utility)

    private struct Retry {
        let target, fingerprint: String
        /// The app on screen when the connection dropped: resumed only if the host kept it.
        var app: String?
        var number = 0
    }

    init() {
        if let data = try? Data(contentsOf: aliasesURL),
           let saved = try? JSONDecoder().decode([String: String].self, from: data) { aliases = saved }
        updateHosts()
    }

    var canConnect: Bool { phase == .idle && !address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    var isWorking: Bool { phase != .idle && phase != .viewing }
    var canCopyHostText: Bool { phase == .viewing && capabilities?.textClipboard == true && access?.view == true && access?.clipboardRead == true }
    /// The clipboard carries formatted text and pictures too.
    var richClipboard: Bool { capabilities?.richClipboard == true }
    var canSendText: Bool { phase == .viewing && capabilities?.textClipboard == true && access?.view == true && access?.clipboardWrite == true }
    var canChat: Bool { phase == .viewing && capabilities?.sessionChat == true && access?.view == true && access?.chat == true }
    /// Files each way (DESK-4): the host receives what this Mac sends.
    var canSendFiles: Bool { capabilities?.fileTransfer == true && access?.view == true && access?.fileReceive == true }
    var canReceiveFiles: Bool { capabilities?.fileTransfer == true && access?.view == true && access?.fileSend == true }

    func scan() {
        guard !scanning else { return }
        scanning = true
        DispatchQueue.global(qos: .utility).async { [weak self] in
            let result = CorePeer.discover()
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.scanning = false
                self.discovered = result
                self.updateHosts()
            }
        }
    }

    func select(_ host: HostEntry) {
        guard phase == .idle else { return }
        address = host.address
        error = nil
    }

    /// Nothing answers a wake packet: the host is discovered again once it's awake.
    func wake(_ host: HostEntry) {
        guard phase == .idle, let fingerprint = host.fingerprint else { return }
        (error, hostNote) = (nil, "Waking \(host.name)…")
        let name = Host.current().localizedName ?? "Mac"
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { try CorePeer.wake(fingerprint, name: name) }
            DispatchQueue.main.async {
                guard let self else { return }
                switch result {
                case let .success(through):
                    self.hostNote = "Asked \(host.name) to wake" + (through.map { ", through \($0)" } ?? "") + ". Give it a moment, then connect."
                case let .failure(error):
                    self.hostNote = nil
                    if self.phase == .idle { self.error = error.localizedDescription }
                }
            }
        }
    }

    func testNetwork(_ host: HostEntry) {
        guard phase == .idle, let fingerprint = host.fingerprint else { return }
        (error, hostNote) = (nil, "Testing the network to \(host.name)…")
        let name = Host.current().localizedName ?? "Mac"
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = NetworkTest.run(directory: CorePeer.dataDirectory, fingerprint: fingerprint, name: name)
            DispatchQueue.main.async {
                guard let self, self.phase == .idle else { return }
                switch result {
                case let .success(test): self.hostNote = "\(host.name): \(test.summary)"
                case let .failure(failure): (self.hostNote, self.error) = (nil, failure.reason)
                }
            }
        }
    }

    func forget(_ host: HostEntry) {
        guard phase == .idle, let fp = host.fingerprint else { return }
        CorePeer.forget(fp)
        aliases = aliases.filter { $0.value != fp }
        saveAliases()
        updateHosts()
        error = nil
    }

    func edit(_ host: HostEntry, name: String, endpoint: String) {
        guard phase == .idle, let fingerprint = host.fingerprint else { return }
        if CorePeer.edit(fingerprint, name: name, address: endpoint) {
            updateHosts()
            if let updated = hosts.first(where: { $0.fingerprint == fingerprint }) { select(updated) }
        } else { error = "Could not save that name or address." }
    }

    func connect() {
        guard canConnect else { return }
        let target = address.trimmingCharacters(in: .whitespacesAndNewlines)
        if PairingLink.isLink(target) { return accept(target) }
        let expected = hosts.first(where: { $0.address == target && $0.fingerprint != nil })?.fingerprint
            ?? aliases[target.lowercased()]
        dial(target, expected: expected)
    }

    /// Pairs by a host's link (TRUST-2), then connects as to any saved computer.
    private func accept(_ link: String) {
        let id = UUID()
        generation = id
        address = ""
        error = nil
        hostNote = nil
        phase = .connecting
        work.async { [weak self] in
            let name = Host.current().localizedName ?? "Streetlight for Mac"
            let result = Result { try PairingLink.accept(link, name: name, directory: CorePeer.dataDirectory) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                switch result {
                case let .success(host):
                    self.updateHosts()
                    self.address = host.address
                    self.dial(host.address, expected: host.fingerprint)
                case let .failure(error): self.end(error.localizedDescription)
                }
            }
        }
    }

    private func dial(_ target: String, expected: String?) {
        let id = UUID()
        generation = id
        error = nil
        hostNote = nil
        hostName = nil
        stats = LinkStats()
        phase = .connecting
        let codecs: [Codec] = canHEVC ? [.h264, .hevc] : [.h264]
        work.async { [weak self] in
            let result = Result { try CorePeer.connect(target, codecs: codecs, expected: expected) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else {
                    if case let .success((peer, _)) = result { peer.close() }
                    return
                }
                switch result {
                case let .success((peer, welcome)): self.connected(peer, welcome: welcome, target: target, id: id)
                case let .failure(error):
                    if self.retry != nil && !error.localizedDescription.contains("identity changed") { self.scheduleRetry() }
                    else { self.end(error.localizedDescription) }
                }
            }
        }
    }

    private func connected(_ peer: CorePeer, welcome: HostWelcome, target: String, id: UUID) {
        self.peer = peer
        let knownAtAddress = hosts.first { $0.fingerprint != nil && $0.address == welcome.host_addr }?.fingerprint
        if [aliases[target.lowercased()], knownAtAddress].compactMap({ $0 }).contains(where: { $0 != welcome.host_fingerprint }) {
            end("This address presented a different host identity. Verify the host before forgetting the saved device and pairing again.")
            return
        }
        hostName = welcome.host_name
        currentFingerprint = welcome.host_fingerprint
        if retry != nil && !welcome.paired { end("The host no longer trusts this Mac. Reconnect manually to request approval."); return }
        if welcome.paired {
            remember(target, welcome.host_fingerprint)
            start(peer, id: id, capabilities: welcome.capabilities)
            return
        }
        guard let pin = CorePeer.pin() else { end("Could not generate a secure pairing PIN."); return }
        self.pin = pin
        phase = .pairing
        work.async { [weak self] in
            let result = Result { try peer.pair(pin: pin) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                self.pin = nil
                switch result {
                case .success:
                    self.remember(target, welcome.host_fingerprint)
                    self.start(peer, id: id, capabilities: welcome.capabilities)
                case let .failure(error): self.end(error.localizedDescription)
                }
            }
        }
    }

    private func start(_ peer: CorePeer, id: UUID, capabilities: DesktopCapabilities?) {
        self.capabilities = capabilities
        guard let (request, listDisplays, selection) = desktopRequest(capabilities) else { return }
        if let resume = retry?.app, capabilities?.appSessions == true {
            // Back after a dropout: into the same game if the host kept it, never relaunching one.
            phase = .starting
            work.async { [weak self] in
                let game = (try? peer.appSession()) ?? nil
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.generation == id else { return }
                    if game?.resumes(resume) == true, let app = self.appRequest(resume) {
                        self.runStream(peer, id: id, request: app, selection: nil, listDisplays: false)
                    } else {
                        self.runStream(peer, id: id, request: request, selection: selection, listDisplays: listDisplays)
                    }
                }
            }
        } else {
            runStream(peer, id: id, request: request, selection: selection, listDisplays: listDisplays)
        }
        exchanges.async { [weak self] in
            let apps = (try? peer.apps()) ?? []
            let game = (try? peer.appSession()) ?? nil
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                self.apps = apps
                self.hostGame = game
            }
            // One at a time, behind any other exchange; a tile shows its colours until then.
            for app in apps {
                guard let data = peer.artwork(app.id) else { continue }
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.generation == id, let image = Image(artwork: data) else { return }
                    self.artwork[app.id] = image
                }
            }
        }
    }

    /// The desktop stream this Mac asks for, whether to list the host's displays, and the monitors
    /// to stream; or nil after ending with the reason.
    private func desktopRequest(_ capabilities: DesktopCapabilities?) -> (StreamRequest, Bool, RemoteDisplayTarget?)? {
        plannedSpread = nil
        var chosen = codec
        var useVirtual = virtualDisplay
        if let capabilities {
            guard let shared = shared(chosen, capabilities) else {
                end("This host and Mac have no video codec in common."); return nil
            }
            chosen = shared
            if useVirtual && !capabilities.virtual_display { useVirtual = false }
            if !useVirtual && !capabilities.mirror { useVirtual = capabilities.virtual_display }
            if !useVirtual && !capabilities.mirror { end("This host has no shareable displays."); return nil }
        }
        var (width, height) = useVirtual ? virtualResolution.dimensions : (1920, 1080)
        if useVirtual, virtualResolution == .window, let viewPixels, viewPixels.0 >= 64, viewPixels.1 >= 64 {
            (width, height) = viewPixels
        }
        let request = StreamRequest(display: .init(width: width, height: height, virtual_display: useVirtual), codec: chosen)
        // Each of this Mac's screens: one picture of all of them, a window on each.
        if useVirtual, virtualResolution == .screens, capabilities?.displayLayout == true, let screens = ScreenLayout.current() {
            do {
                let (matched, tiles) = try CorePeer.layoutRequest(screens.layout, request)
                plannedSpread = ScreenSpread(screens: screens.screens, tiles: tiles)
                return (matched, false, .match(screens.layout))
            } catch { end(error.localizedDescription); return nil }
        }
        return (request, !useVirtual && capabilities?.displaySelection == true, nil)
    }

    /// `wanted`, or what this Mac and the host both have in its place.
    private func shared(_ wanted: Codec, _ capabilities: DesktopCapabilities) -> Codec? {
        // Sharp text needs the host's 4:4:4 encoder; without it, plain H.264.
        if wanted == .sharp && capabilities.fullChroma && capabilities.codecs.contains(Codec.h264.rawValue) { return .sharp }
        return [wanted == .sharp ? .h264 : wanted, .h264, .hevc].first {
            ($0 != .hevc || canHEVC) && capabilities.codecs.contains($0.rawValue)
        }
    }

    /// What a game can have of its own here (GAME-12).
    var gameChoices: GameChoices? {
        guard let peer else { return nil }
        let pictures = [(1280, 720, 60), (1920, 1080, 60), (1920, 1080, 120), (2560, 1440, 60), (2560, 1440, 120), (3840, 2160, 60)]
        return GameChoices(
            pictures: pictures.map { .init(label: "\($0.0) × \($0.1) at \($0.2)", size: [$0.0, $0.1], fps: $0.2) },
            bitrates: [4, 10, 20, 40, 80].map { (label: "Up to \($0) Mbps", kbps: $0 * 1000) },
            codecs: ([.h264] + (canHEVC ? [.hevc] : []) as [Codec]).map { (label: $0.label, name: $0.rawValue) },
            load: peer.gameSettings,
            save: { app, settings in
                do { try peer.setGameSettings(app, settings); return nil } catch { return error.localizedDescription }
            })
    }

    /// Restart the stream with an app from the host's list, or with the desktop for nil. An app
    /// gets a monitor of its own when the host can make one.
    func launch(_ app: RemoteApp?) {
        guard phase == .viewing, app?.id != runningApp, let peer, let previous = media else { return }
        let request: StreamRequest, listDisplays: Bool, selection: RemoteDisplayTarget?
        if let app {
            guard apps.contains(app), let wanted = appRequest(app.id) else { return }
            request = wanted
            listDisplays = false
            selection = nil
            plannedSpread = nil
        } else {
            guard let desktop = desktopRequest(capabilities) else { return }
            (request, listDisplays, selection) = desktop
        }
        control = false
        input.peer = nil
        focused = false
        runStream(peer, id: generation, request: request, selection: selection, listDisplays: listDisplays, previous: previous)
    }

    /// An app stream, on a monitor of its own when the host can make one. A kept game resumes at
    /// its own size whatever this asks for.
    private func appRequest(_ id: String) -> StreamRequest? {
        let settings = peer?.gameSettings(id) ?? GameSettings()
        let wanted = settings.codec.flatMap(Codec.init) ?? codec
        guard let codec = capabilities.map({ shared(wanted, $0) }) ?? wanted else { return nil }
        let own = capabilities?.virtual_display != false
        var (width, height) = own ? virtualResolution.dimensions : (1920, 1080)
        if let size = settings.size, size.count == 2 { (width, height) = (size[0], size[1]) }
        return StreamRequest(display: .init(width: width, height: height, fps: settings.fps ?? 60, virtual_display: own), codec: codec,
                             bitrate_kbps: settings.bitrate_kbps ?? Int(quality), app: id)
    }

    /// Asks the host again which game it keeps, for the app grid as it opens.
    func refreshGame() {
        guard let peer, capabilities?.appSessions == true else { return }
        let id = generation
        exchanges.async { [weak self] in
            let game = (try? peer.appSession()) ?? nil
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                self.hostGame = game
            }
        }
    }

    /// Quits the game the host keeps. If it is on this Mac's screen, the desktop comes back first:
    /// leaving the game hands it to the host to keep, and then it is quit.
    func quitGame() {
        guard let game = hostGame, let peer else { return }
        if runningApp == game.id { launch(nil) }
        let id = generation
        work.async { [weak self] in
            let after = (try? peer.appSession(quit: game.id)) ?? nil
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                self.hostGame = after
            }
        }
    }

    private func runStream(_ peer: CorePeer, id: UUID, request: StreamRequest, selection: RemoteDisplayTarget?,
                           listDisplays: Bool, previous: DesktopMedia? = nil) {
        phase = .starting
        let media = DesktopMedia(muted: muted) { [weak peer] in peer?.refreshPicture() }
        self.media = media
        // A game's request already has the bitrate it wants.
        let kbps = request.app == nil ? quality : 20_000
        let privacy = virtualDisplay ? privacy : .off
        let pacing = pacing
        work.async { [weak self] in
            peer.setPrivacyScreen(privacy)
            peer.setPacing(pacing)
            if let previous { withExtendedLifetime(previous) { peer.stop() } }
            let result = Result {
                let list = listDisplays ? try peer.displays() : nil
                let chosen = selection ?? list?.default_id.map(RemoteDisplayTarget.display)
                let info = try peer.start(request, media: media, target: chosen)
                if kbps != 20_000 { peer.setBitrate(kbps) }
                return (info, list, chosen)
            }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                switch result {
                case let .success((info, list, chosen)):
                    self.displayList = list
                    self.target = chosen
                    if case .match = chosen { self.spread = self.plannedSpread } else { self.spread = nil }
                    self.runningApp = request.app
                    if let app = request.app, let game = self.hostGame, game.id != app {
                        self.hostGame = nil // Starting another game quit the kept one.
                    }
                    self.began(peer, info: info, media: media)
                    // Others can ask this Mac to watch only while it follows the room.
                    if self.capabilities?.multiViewer == true {
                        self.roomAction { try $0.followViewers() }
                    }
                case let .failure(error):
                    // Another viewer has the desktop: this Mac can ask it to let it watch.
                    if error.localizedDescription.contains("host busy"), self.capabilities?.multiViewer == true,
                       request.app == nil, previous == nil {
                        self.media = nil
                        self.phase = .busy
                    } else { self.end(error.localizedDescription) }
                }
            }
        }
    }

    private func began(_ peer: CorePeer, info: StreamInfo, media: DesktopMedia) {
        self.info = info
        screenWindows?.close()
        screenWindows = spread.map { ScreenWindows($0, model: self, media: media, info: info) { [weak self] in self?.end() } }
        access = peer.access
        epoch = peer.sessionEpoch
        retry = nil
        input.peer = peer
        files.streamStarted(peer, epoch: epoch, host: currentFingerprint ?? "", send: canSendFiles, receive: canReceiveFiles)
        phase = .viewing
        media.setMuted(muted)
    }

    /// Asks the viewer in control to let this Mac watch (DESK-6).
    func askToWatch() {
        guard phase == .busy, let peer, let wanted = desktopRequest(capabilities) else { return }
        let id = generation
        phase = .asking
        let media = DesktopMedia(muted: muted) { [weak peer] in peer?.refreshPicture() }
        self.media = media
        // The host takes only its network settings: the picture is the stream's.
        let request = wanted.0
        let fullChroma = canSharp && capabilities?.fullChroma == true
        work.async { [weak self] in
            let result = Result { try peer.watch(request, fullChroma: fullChroma, media: media) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                switch result {
                case let .success(info): self.began(peer, info: info, media: media)
                case let .failure(error): self.end(error.localizedDescription)
                }
            }
        }
    }

    /// Whether the PC can have this Mac's microphone; only the viewer in control may use it.
    var microphoneOffered: Bool { peer?.supportsMicrophone == true && access?.control == true }

    /// Turns this device's microphone on for the PC, or off (GAME-10). The host is told first, and shows it.
    func toggleMicrophone() {
        guard phase == .viewing, let peer, !microphoneBusy else { return }
        microphoneBusy = true
        if microphoneOn {
            endMicrophone()
            exchanges.async { [weak self] in
                try? peer.setMicrophone(false)
                DispatchQueue.main.async { self?.microphoneBusy = false }
            }
            return
        }
        MicrophoneCapture.authorize { [weak self] allowed in
            guard let self else { return }
            guard allowed else { return self.microphoneFailed(MicrophoneError.refused) }
            self.exchanges.async { [weak self] in
                let result = Result { try peer.setMicrophone(true) }
                DispatchQueue.main.async { self?.microphoneAnswered(result, from: peer) }
            }
        }
    }

    private func microphoneAnswered(_ result: Result<Void, Error>, from peer: CorePeer) {
        do {
            try result.get()
            // The stream may have ended meanwhile, and the microphone with it.
            guard phase == .viewing, self.peer === peer else { microphoneBusy = false; return }
            microphone = try MicrophoneCapture { [weak peer] in peer?.pushMicrophone($0) }
            microphoneOn = true
            microphoneBusy = false
            let timer = Timer(timeInterval: 0.25, repeats: true) { [weak self, weak peer] _ in
                MainActor.assumeIsolated {
                    guard let self else { return }
                    guard let peer, peer.microphone else { return self.endMicrophone() }
                    guard self.microphone?.goesOn() != true else { return }
                    self.endMicrophone()
                    self.exchanges.async { try? peer.setMicrophone(false) }
                }
            }
            RunLoop.main.add(timer, forMode: .common)
            microphoneTimer = timer
        } catch {
            endMicrophone()
            exchanges.async { try? peer.setMicrophone(false) }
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
    }

    /// Starts saving the stream into the Movies folder, or stops (DESK-15).
    func toggleRecording() {
        guard phase == .viewing, let peer else { return }
        if recording != nil {
            recordingTimer?.invalidate()
            exchanges.async { [weak self] in
                let done = peer.stopRecording()
                DispatchQueue.main.async { self?.finishRecording(done ?? self?.recording) }
            }
            return
        }
        let folder = FileManager.default.urls(for: .moviesDirectory, in: .userDomainMask).first
            ?? FileManager.default.homeDirectoryForCurrentUser
        let url = folder.appendingPathComponent(RecordingStatus.fileName(host: hostName ?? "host"))
        do {
            try peer.startRecording(url)
            recording = .starting
            recordingNote = peer.supportsRecordingNotice ? "Recording to \(url.lastPathComponent). The host shows that this Mac records."
                : "Recording to \(url.lastPathComponent)."
            let timer = Timer(timeInterval: 0.5, repeats: true) { [weak self] _ in MainActor.assumeIsolated { self?.pollRecording() } }
            RunLoop.main.add(timer, forMode: .common)
            recordingTimer = timer
        } catch { recordingNote = error.localizedDescription }
    }

    private func pollRecording() {
        guard recording != nil, let peer else { finishRecording(recording); return }
        if let now = peer.recordingStatus(), now.error == nil { recording = now; return }
        // Stopped with the stream, or by an error: the files so far stay.
        finishRecording(peer.stopRecording() ?? recording)
    }

    private func finishRecording(_ done: RecordingStatus?) {
        recordingTimer?.invalidate()
        recordingTimer = nil
        if recording != nil, let note = done?.saved {
            recordingNote = note
            DispatchQueue.main.asyncAfter(deadline: .now() + 8) { [weak self] in
                if self?.recordingNote == note { self?.recordingNote = nil }
            }
        }
        recording = nil
    }

    func answer(_ ask: ViewerRoom.Ask, allow: Bool) { roomAction { try $0.answer(ask.id, allow: allow) } }
    func giveControl(_ viewer: ViewerRoom.Viewer) { roomAction { try $0.giveControl(to: viewer.id) } }
    func askControl() { roomAction { try $0.askControl() } }
    func askToPlay() { roomAction { try $0.askToPlay() } }
    func letPlay(_ viewer: ViewerRoom.Viewer, _ play: Bool) { roomAction { try $0.letPlay(viewer.id, play) } }

    private func roomAction(_ act: @escaping (CorePeer) throws -> ViewerRoom) {
        guard let peer else { return }
        let id = generation
        exchanges.async { [weak self] in
            let result = Result { try act(peer) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                switch result {
                case let .success(room): self.noteRoom(room)
                case let .failure(error): self.roomMessage = error.localizedDescription
                }
            }
        }
    }

    private func noteRoom(_ now: ViewerRoom) {
        let playAsks = Set(now.askingToPlay.map(\.id)).subtracting(room?.askingToPlay.map(\.id) ?? [])
        if !now.newAsks(since: room).isEmpty || !playAsks.isEmpty { NSApp.requestUserAttention(.informationalRequest) }
        // Control went to another viewer: this Mac's keyboard and mouse stop.
        if room?.inControl == true && !now.inControl { control = false }
        let played = room?.playsAlong == true
        room = now
        roomMessage = nil
        if played && !now.playsAlong && !control { controllers.stop() }
        playAlong()
    }

    /// While this Mac watches and may play (GAME-13), its controllers go to the host, and nothing else.
    private func playAlong() {
        guard phase == .viewing, !control, room?.playsAlong == true, !controllers.active, let peer else { return }
        controllers.start(peer)
    }

    func selectDisplay(_ selection: RemoteDisplayTarget) {
        guard phase == .viewing, selection != target, let peer, let previous = media, let info else { return }
        control = false
        input.peer = nil
        focused = false
        runStream(peer, id: generation, request: StreamRequest(display: .init(virtual_display: false), codec: info.codec),
                  selection: selection, listDisplays: true, previous: previous)
    }

    /// The stream view's size in pixels as it lays out. With "Fit this window", the host's monitor
    /// takes it once it has held for a moment, windows and all (DESK-2).
    func viewResized(width: Int, height: Int) {
        let size = (width & ~1, height & ~1)
        guard size.0 >= 64, size.1 >= 64 else { return }
        viewPixels = size
        resizeJob?.cancel()
        guard virtualDisplay, virtualResolution == .window, phase == .viewing, runningApp == nil, target == nil,
              let peer, let info, (info.width, info.height) != size else { return }
        let id = generation
        let job = DispatchWorkItem { [weak self] in
            guard let self, self.generation == id, self.phase == .viewing, peer.resizesDisplay else { return }
            self.work.async { [weak self] in
                let result = Result { try peer.resizeDisplay(width: size.0, height: size.1) }
                DispatchQueue.main.async {
                    guard let self, self.generation == id, self.phase == .viewing else { return }
                    switch result {
                    case let .success(info):
                        self.info = info
                        self.epoch = peer.sessionEpoch
                        self.files.streamRestarted(epoch: self.epoch)
                    case let .failure(error):
                        NSLog("Streetlight: the host's monitor can't follow the window: %@", error.localizedDescription)
                    }
                }
            }
        }
        resizeJob = job
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.4, execute: job)
    }

    func selectQuality(_ kbps: UInt32) { quality = kbps; peer?.setBitrate(kbps) }

    func sendShortcut(_ codes: [UInt16]) {
        guard phase == .viewing, control, access?.control != false, let peer else { return }
        input.release()
        for code in codes { peer.key(code, true) }
        for code in codes.reversed() { peer.key(code, false) }
    }

    func tick() {
        guard phase == .viewing, let peer else { return }
        if let reason = peer.stopReason {
            let plan = currentFingerprint.map { Retry(target: address.trimmingCharacters(in: .whitespacesAndNewlines), fingerprint: $0, app: runningApp) }
            if peer.reconnectable, let plan {
                end(keepFiles: true)
                retry = plan
                scheduleRetry()
            } else { end(reason) }
            return
        }
        // Pictures handed to the player: it refuses them while it can't keep up.
        if let media { peer.reportPlayback(decoded: media.counts.video, errors: 0) }
        stats = peer.stats
        // The host can change this device's grant during a stream.
        if let now = peer.access, now != access {
            access = now
            files.accessChanged(send: canSendFiles, receive: canReceiveFiles)
        }
        let lock = peer.lockMessage
        if lock != lockMessage { lockMessage = lock }
        guard capabilities?.multiViewer == true else { return }
        if let now = peer.viewers, now != room { noteRoom(now) }
        // The stream this Mac watches went on at another size, under new keys.
        let now = peer.sessionEpoch
        if room?.inControl == false, now != 0, now != epoch, let info {
            epoch = now
            let (width, height) = peer.streamSize
            self.info = StreamInfo(width: width, height: height, fps: info.fps, codec: info.codec, audio_channels: info.audio_channels,
                                   audio_sample_rate: info.audio_sample_rate, cursor_metadata: info.cursor_metadata)
            files.streamRestarted(epoch: now)
        }
    }

    func copyHostText() {
        guard canCopyHostText, !clipboardBusy, let peer else { return }
        if richClipboard { return copyHostClipboard(peer) }
        let id = generation
        clipboardBusy = true
        clipboardMessage = nil
        exchanges.async { [weak self] in
            let result = Result { try peer.copyHostText() }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                self.clipboardBusy = false
                switch result {
                case .success(let text?):
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(text, forType: .string)
                    self.clipboardMessage = "Copied the host's text to this Mac's clipboard."
                case .success(nil): self.clipboardMessage = "The host's clipboard has no text."
                case .failure(let error): self.clipboardMessage = error.localizedDescription
                }
            }
        }
    }

    /// Formatted text and pictures as well as text, each way (DESK-3).
    private func copyHostClipboard(_ peer: CorePeer) {
        let id = generation, epoch = self.epoch
        clipboardBusy = true
        clipboardMessage = nil
        exchanges.async { [weak self] in
            let result = Result { try peer.copyHostClipboard(epoch: epoch) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                self.clipboardBusy = false
                switch result {
                case .success(let content?):
                    content.put(on: .general)
                    self.clipboardMessage = "Copied the host's \(content.kind) to this Mac's clipboard."
                case .success(nil): self.clipboardMessage = "The host's clipboard has nothing to copy."
                case .failure(let error): self.clipboardMessage = error.localizedDescription
                }
            }
        }
    }

    private func sendClipboard(_ peer: CorePeer) {
        guard let content = ClipContent.local(.general) else {
            clipboardMessage = "Copy some text or a picture on this Mac first."
            return
        }
        let id = generation, epoch = self.epoch
        clipboardBusy = true
        clipboardMessage = nil
        exchanges.async { [weak self] in
            let result = Result { try peer.sendClipboard(content, epoch: epoch) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                self.clipboardBusy = false
                switch result {
                case .success: self.clipboardMessage = "Sent this Mac's \(content.kind) to the host's clipboard."
                case .failure(let error): self.clipboardMessage = error.localizedDescription
                }
            }
        }
    }

    func sendClipboardText() {
        guard canSendText, !clipboardBusy, let peer else { return }
        if richClipboard { return sendClipboard(peer) }
        guard let text = NSPasteboard.general.string(forType: .string), !text.isEmpty else {
            clipboardMessage = "Copy some text on this Mac first."
            return
        }
        guard text.utf8.count <= 64 * 1024 else { clipboardMessage = "The text is larger than 64 KiB."; return }
        let id = generation
        clipboardBusy = true
        clipboardMessage = nil
        exchanges.async { [weak self] in
            let result = Result { try peer.sendText(text) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == id else { return }
                self.clipboardBusy = false
                switch result {
                case .success: self.clipboardMessage = "Sent this Mac's text to the host's clipboard."
                case .failure(let error): self.clipboardMessage = error.localizedDescription
                }
            }
        }
    }

    /// nil when the exchange failed or the stream it was for has ended.
    func chat(_ action: ViewerChatAction) async -> ViewerChatReply? {
        guard canChat, let peer else { return nil }
        let id = generation, epoch = self.epoch
        let reply: ViewerChatReply? = await withCheckedContinuation { done in
            exchanges.async { done.resume(returning: try? peer.chat(action, epoch: epoch)) }
        }
        guard generation == id, phase == .viewing else { return nil }
        return reply
    }

    /// About a minute: a KDE host keeps the stream's monitor for 90 s (DESK-1).
    static let retrySeconds = [1, 2, 4, 8, 15, 30]

    private func scheduleRetry() {
        guard var attempt = retry, attempt.number < Self.retrySeconds.count else { end("The connection stayed offline. Try connecting again."); return }
        backoffSeconds = Self.retrySeconds[attempt.number]
        attempt.number += 1
        retry = attempt
        phase = .reconnecting
        let job = DispatchWorkItem { [weak self] in
            guard let self, self.phase == .reconnecting, let retry = self.retry else { return }
            self.dial(retry.target, expected: retry.fingerprint)
        }
        retryJob = job
        DispatchQueue.main.asyncAfter(deadline: .now() + .seconds(backoffSeconds), execute: job)
    }

    func refreshPicture() { if phase == .viewing { peer?.refreshPicture() } }

    /// With `keepFiles`, the viewer reconnects: a transfer the dropout stopped waits for it.
    func end(_ message: String? = nil, keepFiles: Bool = false, onFinished: (() -> Void)? = nil) {
        let wasViewing = phase == .viewing
        files.streamEnded(keep: keepFiles)
        retryJob?.cancel()
        retryJob = nil
        retry = nil
        currentFingerprint = nil
        generation = UUID()
        control = false
        input.peer = nil
        let old = peer, oldMedia = media
        peer = nil
        info = nil
        displayList = nil
        target = nil
        finishRecording(recording) // Stopping the stream finishes its file.
        endMicrophone()
        screenWindows?.close()
        screenWindows = nil
        spread = nil
        access = nil
        capabilities = nil
        apps = []
        hostGame = nil
        artwork = [:]
        runningApp = nil
        epoch = 0
        clipboardBusy = false
        clipboardMessage = nil
        room = nil
        roomMessage = nil
        lockMessage = nil
        media = nil
        pin = nil
        phase = .idle
        error = message
        if let old {
            draining += 1
            if !wasViewing { old.close() } // Interrupt blocked pairing or startup.
            work.async { [weak self] in
                // Keep the callback context alive until Rust has joined its receiver.
                withExtendedLifetime(oldMedia) { if oldMedia != nil { old.stop() } }
                old.close()
                DispatchQueue.main.async { [weak self] in
                    self?.draining -= 1
                    onFinished?()
                }
            }
        } else if draining > 0, let onFinished {
            // Closing the app immediately after pressing Disconnect must still
            // wait for the in-flight local teardown.
            work.async { DispatchQueue.main.async { onFinished() } }
        } else {
            onFinished?()
        }
    }

    func prepareToQuit(onFinished: @escaping () -> Void) -> Bool {
        guard peer != nil || draining > 0 else { return false }
        end(onFinished: onFinished)
        return true
    }

    private var aliasesURL: URL { URL(fileURLWithPath: CorePeer.dataDirectory).appendingPathComponent("addresses.json") }
    private func saveAliases() {
        if let data = try? JSONEncoder().encode(aliases) { try? data.write(to: aliasesURL, options: .atomic) }
    }
    private func remember(_ target: String, _ fp: String) {
        aliases[target.lowercased()] = fp
        saveAliases()
        updateHosts()
    }
    private func updateHosts() {
        let known = CorePeer.knownHosts().map { entry in
            var item = entry
            item.online = discovered.contains { $0.address == entry.address }
            return item
        }
        hosts = known + discovered.filter { candidate in !known.contains { $0.address == candidate.address } }
    }
}
