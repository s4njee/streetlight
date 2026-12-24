import AppKit
import Combine
import SwiftUI

#if !STREETLIGHT_VIEWER_CHECKS
@main
struct StreetlightApp: App {
    @StateObject private var model = ViewerModel()
    @StateObject private var host = MacHostModel()
    @NSApplicationDelegateAdaptor private var delegate: ViewerAppDelegate

    var body: some Scene {
        Window("Streetlight", id: "viewer") {
            ViewerWindow(model: model)
                .frame(minWidth: 760, minHeight: 540)
                .preferredColorScheme(.dark)
                .onAppear { delegate.model = model; delegate.host = host }
        }
        .defaultSize(width: 1080, height: 690)
        .commands {
            // Another viewer beside this one, for another host (VIEW-6). Each is an app of its own.
            CommandGroup(replacing: .newItem) {
                Button("New Viewer") {
                    let another = NSWorkspace.OpenConfiguration()
                    another.createsNewApplicationInstance = true
                    NSWorkspace.shared.openApplication(at: Bundle.main.bundleURL, configuration: another)
                }.keyboardShortcut("n")
            }
            CommandGroup(after: .help) { Button("Save Support File…") { SupportFile.save() } }
        }
        Window("Share this Mac", id: "share") {
            MacHostWindow(host: host).frame(minWidth: 550, minHeight: 470)
                .preferredColorScheme(.dark)
                .onAppear { delegate.host = host }
        }.defaultSize(width: 640, height: 510)
    }
}

private final class ViewerAppDelegate: NSObject, NSApplicationDelegate {
    weak var model: ViewerModel?
    weak var host: MacHostModel?

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        let group = DispatchGroup()
        var waiting = false
        group.enter()
        if model?.prepareToQuit(onFinished: { group.leave() }) == true { waiting = true } else { group.leave() }
        group.enter()
        if host?.prepareToQuit(onFinished: { group.leave() }) == true { waiting = true } else { group.leave() }
        guard waiting else { return .terminateNow }
        group.notify(queue: .main) { sender.reply(toApplicationShouldTerminate: true) }
        return .terminateLater
    }
}
#endif

// Blackbird's desktop design informs the dense chrome, charcoal surfaces, thin
// separators, amber actions, and the sidebar/status hierarchy. No shared runtime UI dependency.
enum Chrome {
    static func rgb(_ value: UInt32) -> Color {
        Color(red: Double(value >> 16 & 255) / 255, green: Double(value >> 8 & 255) / 255,
              blue: Double(value & 255) / 255)
    }
    static let app = rgb(0x101214), sidebar = rgb(0x16191c), toolbar = rgb(0x131619)
    static let elevated = rgb(0x1a1e22), rule = rgb(0x2a2e33), muted = rgb(0x9aa0a7)
    static let text = rgb(0xe8eaed), amber = rgb(0xf59e0b), amberText = rgb(0xf8c777)
    static let success = rgb(0x61ca76), problem = rgb(0xf2937e)
}

struct ChromeButton: ButtonStyle {
    var prominent = false
    @Environment(\.isEnabled) private var enabled
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: 12, weight: .semibold))
            .padding(.horizontal, 11)
            .frame(height: 29)
            .foregroundStyle(prominent ? Chrome.app : Chrome.text)
            .background(prominent ? Chrome.amber : Chrome.elevated, in: RoundedRectangle(cornerRadius: 6))
            .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Chrome.rule, lineWidth: prominent ? 0 : 1))
            .opacity(!enabled ? 0.48 : (configuration.isPressed ? 0.74 : 1))
    }
}

struct ViewerWindow: View {
    @ObservedObject var model: ViewerModel
    var preview = false
    @FocusState private var addressFocused: Bool
    @State private var editing: HostEntry?
    @State private var pairingLink: PairingLink?
    @State private var sessionPanel = false
    @State private var launcher = false
    @State private var viewersPanel = false
    @Environment(\.openWindow) private var openWindow
    private let timer = Timer.publish(every: 0.5, on: .main, in: .common).autoconnect()

    var body: some View {
        VStack(spacing: 0) {
            toolbar
            line
            HStack(spacing: 0) {
                sidebar
                Rectangle().fill(Chrome.rule).frame(width: 1)
                detail.frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            line
            statusBar
        }
        .background(Chrome.app)
        .foregroundStyle(Chrome.text)
        .tint(Chrome.amber)
        .task { if !preview { model.scan(); addressFocused = true } }
        .onReceive(timer) { _ in model.tick() }
        .onDisappear { model.end() }
        .onOpenURL { url in
            if model.phase == .idle { pairingLink = PairingLink(url.absoluteString) }
        }
        .alert("Pair with this computer?", isPresented: Binding(get: { pairingLink != nil }, set: { if !$0 { pairingLink = nil } }), presenting: pairingLink) { link in
            Button("Pair") { model.address = link.text; model.connect() }
            Button("Cancel", role: .cancel) {}
        } message: { link in
            Text("The link is for “\(link.name)” at \(link.address). Only go on if you just opened it from your own computer’s code.")
        }
        .sheet(item: $editing) { host in
            ProfileEditor(host: host) { name, address in model.edit(host, name: name, endpoint: address) }
        }
    }

    @AppStorage("showStatistics") private var showStatistics = false
    @AppStorage(ReleaseShortcut.escapeKey) private var escapeReleases = true

    private var toolbar: some View {
        HStack(spacing: 9) {
            Image(systemName: "display").font(.system(size: 15, weight: .semibold))
                .foregroundStyle(Chrome.amber)
                .frame(width: 31, height: 29)
                .background(Chrome.amber.opacity(0.10), in: RoundedRectangle(cornerRadius: 6))
                .accessibilityHidden(true)
            Text("Streetlight").font(.system(size: 13, weight: .semibold))
            Text("/").foregroundStyle(Chrome.muted)
            Text("Desktop viewer").font(.system(size: 12)).foregroundStyle(Chrome.muted)
            Spacer()
            if model.phase == .viewing {
                Menu {
                    if let list = model.displayList, list.displays.count > 1 {
                        Section("Display") {
                            ForEach(list.displays) { screen in
                                Button {
                                    model.selectDisplay(.display(screen.id))
                                } label: {
                                    if model.target == .display(screen.id) {
                                        Label(screen.name, systemImage: "checkmark")
                                    } else { Text(screen.name) }
                                }
                            }
                            if list.all { Button("All displays") { model.selectDisplay(.all) } }
                        }
                    }
                    Section("Viewport") {
                        Button("Fit to window") { model.actualPixels = false }
                        Button("Actual pixels (1:1)") { model.actualPixels = true }
                            .help("Scroll to pan. When controlling the host, hold Option to pan locally.")
                        Button("Toggle fullscreen") { NSApp.keyWindow?.toggleFullScreen(nil) }
                    }
                    Section("Quality") {
                        Button("Economy · up to 4 Mbps") { model.selectQuality(4_000) }
                        Button("Balanced · up to 10 Mbps") { model.selectQuality(10_000) }
                        Button("Sharp · up to 20 Mbps") { model.selectQuality(20_000) }
                    }
                    Picker("Frames", selection: $model.pacing) {
                        ForEach(FramePacing.allCases) { Text($0.label).tag($0) }
                    }
                    Toggle("Statistics", isOn: $showStatistics)
                    Toggle("Esc releases control (⌃⌥⇧Z always does)", isOn: $escapeReleases)
                    Section("Send shortcut to host") {
                        Button("Escape") { model.sendShortcut([1]) }
                        Button("Alt–Tab") { model.sendShortcut([56, 15]) }
                        Button("Command–Tab / Super–Tab") { model.sendShortcut([125, 15]) }
                        Button("Command–Space / Super–Space") { model.sendShortcut([125, 57]) }
                    }.disabled(!model.control || model.access?.control == false)
                } label: { Label("Display options", systemImage: "slider.horizontal.3").labelStyle(.iconOnly) }
                    .menuStyle(.borderlessButton).fixedSize().help("Display, zoom, quality, and shortcuts")
                if !model.apps.isEmpty {
                    Button { launcher.toggle() } label: { Label("Apps", systemImage: "square.grid.2x2").labelStyle(.iconOnly) }
                        .buttonStyle(ChromeButton()).help("Start an app or game on the host")
                        .popover(isPresented: $launcher, arrowEdge: .bottom) {
                            AppLauncher(apps: model.apps, artwork: model.artwork, running: model.runningApp,
                                        game: model.hostGame, quit: { model.quitGame() }, choices: model.gameChoices) { app in
                                launcher = false
                                model.launch(app)
                            }
                            .onAppear { model.refreshGame() }
                        }
                }
                Button { model.control.toggle() } label: {
                    Label(model.control ? "View only" : "Take control", systemImage: model.control ? "eye" : "cursorarrow.rays")
                }.buttonStyle(ChromeButton(prominent: !model.control))
                    .disabled(model.access?.control == false)
                    .help(model.access?.control == false ? "The host granted view-only access" : "Toggle remote keyboard, mouse and controllers")
                Button { model.muted.toggle() } label: {
                    Label(model.muted ? "Unmute" : "Mute", systemImage: model.muted ? "speaker.slash" : "speaker.wave.2")
                }.buttonStyle(ChromeButton()).disabled(model.media?.audioWarning != nil)
                if model.microphoneOffered || model.microphoneOn {
                    Button { model.toggleMicrophone() } label: {
                        Label(model.microphoneOn ? "Turn microphone off" : "Turn microphone on", systemImage: model.microphoneOn ? "mic.fill" : "mic.slash")
                            .labelStyle(.iconOnly)
                    }.buttonStyle(ChromeButton(prominent: model.microphoneOn)).disabled(model.microphoneBusy)
                        .help(model.microphoneOn ? "Turn your microphone off" : "Let the PC's games and calls hear you")
                }
                Button { model.toggleRecording() } label: {
                    Label(model.recording == nil ? "Record" : "Stop recording", systemImage: model.recording == nil ? "record.circle" : "stop.circle")
                        .labelStyle(.iconOnly)
                }.buttonStyle(ChromeButton(prominent: model.recording != nil))
                    .help(model.recording == nil ? "Save the stream in Movies" : "Stop recording")
                Button { sessionPanel.toggle() } label: { Label("Clipboard, files and chat", systemImage: "text.bubble").labelStyle(.iconOnly) }
                    .buttonStyle(ChromeButton()).help("Clipboard, files and chat")
                    .popover(isPresented: $sessionPanel, arrowEdge: .bottom) { ViewerSessionPanel(model: model) }
                if let room = model.room {
                    Button { viewersPanel.toggle() } label: {
                        Label("Viewers", systemImage: room.viewers.count > 1 ? "person.2.fill" : "person.2").labelStyle(.iconOnly)
                    }
                        .buttonStyle(ChromeButton(prominent: !room.asking.isEmpty)).help("Who else watches, and who has control")
                        .popover(isPresented: $viewersPanel, arrowEdge: .bottom) {
                            ViewersList(room: room, message: model.roomMessage, answer: { model.answer($0, allow: $1) },
                                        give: { model.giveControl($0) }, askControl: { model.askControl() },
                                        askToPlay: { model.askToPlay() }, letPlay: { model.letPlay($0, $1) })
                                .padding(16).frame(minWidth: 320)
                        }
                }
                Button { model.refreshPicture() } label: { Label("Refresh picture", systemImage: "arrow.clockwise").labelStyle(.iconOnly) }
                    .buttonStyle(ChromeButton()).help("Request a fresh video keyframe")
                Button { model.end() } label: { Label("Disconnect", systemImage: "xmark") }.buttonStyle(ChromeButton())
            } else {
                if !preview {
                    Button { openWindow(id: "share") } label: { Label("Share this Mac", systemImage: "rectangle.connected.to.line.below") }
                        .buttonStyle(ChromeButton())
                }
                Button { model.scan() } label: {
                    Label(model.scanning ? "Scanning…" : "Scan LAN", systemImage: "arrow.clockwise")
                }.buttonStyle(ChromeButton()).disabled(model.scanning)
                if model.isWorking {
                    Button("Cancel") { model.end() }.buttonStyle(ChromeButton())
                }
            }
        }
        .padding(.horizontal, 14)
        .frame(height: 52)
        .background(Chrome.toolbar)
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                caption("Computers")
                Spacer()
                Text("\(model.hosts.count)").font(.system(size: 11, design: .monospaced)).foregroundStyle(Chrome.muted)
            }.padding(.horizontal, 13)
            if model.hosts.isEmpty {
                Text(model.scanning ? "Looking for Streetlight hosts…" : "No hosts found. Enter an address to connect.")
                    .font(.system(size: 12)).foregroundStyle(Chrome.muted)
                    .padding(.horizontal, 13)
            } else {
                ScrollView {
                    LazyVStack(spacing: 3) {
                        if model.hosts.contains(where: { $0.fingerprint != nil }) {
                            caption("Saved · recent first").frame(maxWidth: .infinity, alignment: .leading).padding(6)
                            ForEach(model.hosts.filter { $0.fingerprint != nil }) { host in hostRow(host) }
                        }
                        if model.hosts.contains(where: { $0.fingerprint == nil }) {
                            caption("On the LAN").frame(maxWidth: .infinity, alignment: .leading).padding(6)
                            ForEach(model.hosts.filter { $0.fingerprint == nil }) { host in hostRow(host) }
                        }
                    }.padding(.horizontal, 7)
                }
            }
            Spacer(minLength: 0)
            Label("Streetlight protocol", systemImage: "lock")
                .font(.system(size: 11)).foregroundStyle(Chrome.muted).padding(.horizontal, 13)
        }
        .padding(.vertical, 13)
        .frame(width: 228)
        .frame(maxHeight: .infinity, alignment: .topLeading)
        .background(Chrome.sidebar)
    }

    private func hostRow(_ host: HostEntry) -> some View {
        let selected = model.address == host.address
        return Button { model.select(host); addressFocused = true } label: {
            HStack(spacing: 9) {
                Image(systemName: host.fingerprint == nil ? "desktopcomputer" : "checkmark.shield")
                    .font(.system(size: 13)).foregroundStyle(selected ? Chrome.amberText : Chrome.muted)
                    .frame(width: 15)
                VStack(alignment: .leading, spacing: 3) {
                    Text(host.name).font(.system(size: 12, weight: .medium)).lineLimit(1)
                    Text(host.address).font(.system(size: 10, design: .monospaced)).foregroundStyle(Chrome.muted).lineLimit(1)
                }
                Spacer(minLength: 1)
                if host.online { Circle().fill(Chrome.success).frame(width: 6, height: 6).accessibilityLabel("Discovered on LAN") }
            }
            .padding(.horizontal, 8).padding(.vertical, 6)
            .background(selected ? Chrome.amber.opacity(0.13) : Color.clear, in: RoundedRectangle(cornerRadius: 5))
            .contentShape(Rectangle())
        }.buttonStyle(.plain)
            .disabled(model.phase != .idle)
            .contextMenu {
                if host.fingerprint != nil && model.phase == .idle {
                    if host.wakes && !host.online { Button("Wake") { model.wake(host) } }
                    Button("Test network") { model.testNetwork(host) }
                    Button("Edit saved host…") { editing = host }
                    Button("Forget paired host", role: .destructive) { model.forget(host) }
                }
            }
    }

    @ViewBuilder private var detail: some View {
        if let info = model.info, let media = model.media, model.phase == .viewing {
            VideoSurface(input: model.input, media: media, info: info, control: model.control, actualPixels: model.actualPixels,
                         pointer: model.pointerSource, relativeAllowed: model.target != .all, pacing: model.pacing,
                         onSize: { model.viewResized(width: $0, height: $1) },
                         onDrop: model.canSendFiles ? { model.files.dropped($0) } : nil,
                         tile: model.spread.flatMap { spread in spread.tiles.first.map { ($0, spread.screens[0]) } }) { model.focused = $0 }
                .background(Color.black)
                .overlay(alignment: .top) {
                    if let message = model.lockMessage {
                        Label(message, systemImage: "lock.fill").font(.system(size: 13, weight: .medium))
                            .padding(.horizontal, 14).padding(.vertical, 9)
                            .background(.regularMaterial, in: Capsule()).padding(.top, 14).allowsHitTesting(false)
                    }
                }
                .overlay(alignment: .topLeading) {
                    VStack(alignment: .leading, spacing: 0) {
                        HStack(spacing: 0) {
                            if let recording = model.recording { RecordingMark(status: recording) }
                            if model.microphoneOn { MicrophoneMark() }
                        }
                        if showStatistics { StreamHealthOverlay(health: model.stats.health).padding(10) }
                    }
                }
                .overlay(alignment: .bottom) {
                    if model.recording == nil, let note = model.recordingNote {
                        Text(note).font(.system(size: 12)).padding(8)
                            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 6)).padding(12)
                    }
                }
                .overlay(alignment: .top) {
                    // Someone asks the viewer in control: answer here without opening the list.
                    if let room = model.room, room.inControl, !(room.asking.isEmpty && room.askingToPlay.isEmpty) {
                        VStack(alignment: .leading, spacing: 8) {
                            ForEach(room.asking) { ask in ViewerAskRow(ask: ask) { model.answer($0, allow: $1) } }
                            ForEach(room.askingToPlay) { viewer in PlayAskRow(viewer: viewer) { model.letPlay($0, $1) } }
                        }
                        .padding(12).frame(maxWidth: 460)
                        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 8))
                        .padding(.top, 12)
                    }
                }
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    switch model.phase {
                    case .pairing: pairing
                    case .connecting: pending("Connecting", "Opening an encrypted connection to \(model.address).")
                    case .reconnecting: pending("Reconnecting", "Trying the saved host again in \(model.backoffSeconds) seconds. Cancel to return to the connection picker.")
                    case .starting: pending("Starting desktop", "Negotiating video and audio with \(model.hostName ?? "the host").")
                    case .busy: busy
                    case .asking: pending("Asking to watch", "Waiting for the viewer in control of \(model.hostName ?? "the host") to answer. They have a minute.")
                    case .idle, .viewing: connection
                    }
                }
                .frame(maxWidth: 482, alignment: .leading)
                .frame(maxWidth: .infinity)
                .padding(34)
            }
        }
    }

    private var connection: some View {
        VStack(alignment: .leading, spacing: 16) {
            caption("Remote desktop")
            Text("Connect to a computer").font(.system(size: 25, weight: .semibold))
            Text("Select a host on your LAN or enter its address. On the first connection, approve pairing on the Linux host.")
                .font(.system(size: 13)).foregroundStyle(Chrome.muted)
            VStack(alignment: .leading, spacing: 12) {
                Text("Host address").font(.system(size: 12, weight: .semibold))
                TextField("Hostname or IP address", text: $model.address)
                    .font(.system(size: 13, design: .monospaced)).textFieldStyle(.roundedBorder)
                    .focused($addressFocused).onSubmit { model.connect() }
                    .accessibilityLabel("Host address")
                HStack {
                    Picker("Video", selection: $model.codec) {
                        Text("H.264").tag(Codec.h264)
                        if model.canHEVC { Text("HEVC").tag(Codec.hevc) }
                        if model.canSharp { Text("Sharp text").tag(Codec.sharp) }
                    }.frame(maxWidth: 165)
                    .help("Sharp text keeps coloured text crisp. The host encodes it on its CPU, so it runs at up to 1440p60 or 4K30; a host without it sends H.264.")
                    Spacer()
                    Text(model.virtualDisplay ? "Virtual output · up to 60 Hz" : "Mirror · up to 1920 × 1080 · 60 Hz").font(.system(size: 11)).foregroundStyle(Chrome.muted)
                }
                Toggle("Create a KDE virtual display", isOn: $model.virtualDisplay).font(.system(size: 12))
                    .help("Off by default. Streetlight normally mirrors an existing host display.")
                if model.virtualDisplay {
                    Picker("Virtual display size", selection: $model.virtualResolution) {
                        ForEach(ViewerModel.VirtualResolution.allCases.filter { $0 != .screens || NSScreen.screens.count > 1 }) { size in
                            Text(size.rawValue).tag(size)
                        }
                    }.font(.system(size: 12))
                    .help("A monitor for each of my screens: the host makes monitors arranged like this Mac's, and each shows full screen on its screen. They share one stream, so they share its frame rate and quality; H.264 takes up to 4096 × 2304 in all, HEVC more.")
                    Picker("Privacy screen", selection: $model.privacy) {
                        ForEach(PrivacyScreen.allCases) { Text($0.label).tag($0) }
                    }.font(.system(size: 12))
                    .help("Keeps the desktop from showing at the PC. Allow it for this Mac on the host's page first. Ctrl+Alt+Shift+Esc on the PC's keyboard ends it and locks the PC.")
                }
                HStack {
                    Text("Port 47800 by default").font(.system(size: 11)).foregroundStyle(Chrome.muted)
                    Spacer()
                    Button("Connect") { model.connect() }.buttonStyle(ChromeButton(prominent: true)).disabled(!model.canConnect)
                }
            }.padding(16)
                .background(Chrome.elevated, in: RoundedRectangle(cornerRadius: 8))
                .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Chrome.rule, lineWidth: 1))
            if let note = model.hostNote {
                Label(note, systemImage: "info.circle").font(.system(size: 12)).foregroundStyle(Chrome.muted)
            }
            if let error = model.error {
                Label(error, systemImage: "exclamationmark.circle")
                    .font(.system(size: 12)).foregroundStyle(Chrome.problem).textSelection(.enabled)
                    .padding(10).frame(maxWidth: .infinity, alignment: .leading)
                    .background(Chrome.problem.opacity(0.08), in: RoundedRectangle(cornerRadius: 5))
            }
        }
    }

    private var pairing: some View {
        VStack(alignment: .leading, spacing: 16) {
            caption("First connection")
            Text("Pair with \(model.hostName ?? "the host")").font(.system(size: 25, weight: .semibold))
            Text("Enter this PIN in the Streetlight host’s local web page or pairing command to approve the Mac.")
                .font(.system(size: 13)).foregroundStyle(Chrome.muted)
            Text(model.pin ?? "").font(.system(size: 34, weight: .medium, design: .monospaced)).tracking(10)
                .foregroundStyle(Chrome.amberText).textSelection(.enabled)
                .padding(14).background(Chrome.elevated, in: RoundedRectangle(cornerRadius: 8))
            Label("Waiting for approval on the host", systemImage: "clock")
                .font(.system(size: 12)).foregroundStyle(Chrome.muted)
        }
    }

    /// Another viewer has the host (DESK-6).
    private var busy: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Someone is using \(model.hostName ?? "this computer")").font(.system(size: 25, weight: .semibold))
            Text("Another viewer has this desktop now. You can ask them to let you watch: they're asked on their screen, and can later hand you control.")
                .font(.system(size: 13)).foregroundStyle(Chrome.muted)
            HStack {
                Button("Ask to watch") { model.askToWatch() }.buttonStyle(ChromeButton(prominent: true))
                Button("Disconnect") { model.end() }.buttonStyle(ChromeButton())
            }
        }
    }

    private func pending(_ title: String, _ subtitle: String) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            ProgressView().controlSize(.small)
            Text(title).font(.system(size: 25, weight: .semibold))
            Text(subtitle).font(.system(size: 13)).foregroundStyle(Chrome.muted)
        }
    }

    private var statusBar: some View {
        HStack(spacing: 9) {
            Circle().fill(model.phase == .viewing ? Chrome.success : (model.isWorking ? Chrome.amber : Chrome.muted))
                .frame(width: 6, height: 6).accessibilityHidden(true)
            if let info = model.info {
                Text(model.hostName ?? "Connected").lineLimit(1)
                Text(info.label).foregroundStyle(Chrome.muted).lineLimit(1)
                if let warning = model.media?.audioWarning {
                    Image(systemName: "speaker.slash").foregroundStyle(Chrome.problem).help(warning).accessibilityLabel(warning)
                }
                Spacer(minLength: 6)
                Text(model.focused ? (escapeReleases ? "Esc releases control" : "⌃⌥⇧Z releases control") : (model.control ? "Click the picture to control" : "View only"))
                    .foregroundStyle(model.control ? Chrome.amberText : Chrome.muted).lineLimit(1)
                Text(String(format: "%.0f fps · %.0f ms · %llu lost", model.stats.fps, model.stats.rtt_ms, model.stats.frames_lost))
                    .monospacedDigit().foregroundStyle(Chrome.muted).lineLimit(1)
            } else {
                Text(model.isWorking ? "Connecting" : "Not connected")
                Spacer()
                Text("LAN · Direct connection").foregroundStyle(Chrome.muted)
            }
        }.font(.system(size: 11)).padding(.horizontal, 13).frame(height: 27).background(Chrome.toolbar)
    }

    private var line: some View { Rectangle().fill(Chrome.rule).frame(height: 1) }
    private func caption(_ text: String) -> some View {
        Text(text.uppercased()).font(.system(size: 10, weight: .semibold)).tracking(1.4).foregroundStyle(Chrome.muted)
    }
}

private struct ProfileEditor: View {
    let host: HostEntry
    let save: (String, String) -> Void
    @Environment(\.dismiss) var dismiss
    @State private var name = ""
    @State private var address = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Edit saved host").font(.headline)
            TextField("Name", text: $name).textFieldStyle(.roundedBorder)
            TextField("Address or hostname", text: $address).textFieldStyle(.roundedBorder)
            Text("The saved identity must still match at the new address.").font(.caption).foregroundStyle(.secondary)
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                Button("Save") { save(name, address); dismiss() }.keyboardShortcut(.defaultAction)
            }
        }.padding(20).frame(width: 380).onAppear { name = host.name; address = host.address }
    }
}
