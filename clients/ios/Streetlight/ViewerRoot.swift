import SwiftUI
import UIKit

private enum Palette {
    static let canvas = Color(red: 11/255, green: 12/255, blue: 13/255)
    static let chrome = Color(red: 21/255, green: 24/255, blue: 27/255)
    static let border = Color(red: 38/255, green: 41/255, blue: 46/255)
    static let amber = Color(red: 245/255, green: 158/255, blue: 11/255)
    static let muted = Color(red: 154/255, green: 160/255, blue: 167/255)
}

struct ViewerRoot: View {
    @StateObject private var model: ViewerModel
    @StateObject private var nearby = NearbyHosts()
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.dynamicTypeSize) private var typeSize
    @ScaledMetric(relativeTo: .body) private var addressLineHeight: CGFloat = 24
    @State private var browse = false
    @State private var reset = false
    @State private var pairingLink: PairingLink?
    @State private var editing: SavedViewerHost?
    @State private var trackpad: SavedViewerHost?
    @State private var diagnostics: ViewerDiagnostics?
    @State private var privacy = false
    @State private var clipboard = false
    @State private var chat = false
    @State private var files = false
    @State private var viewers = false
    @State private var launcher = false
    @State private var fullscreen = false
    @State private var details = false
    @State private var zoom = ViewerZoomRequest(mode: .fit)
    @FocusState private var addressFocus: Bool

    private var usesSidebar: Bool { sizeClass == .regular && !typeSize.isAccessibilitySize }

    @MainActor
    init() {
        let model = ViewerModel()
        #if DEBUG
        let args = ProcessInfo.processInfo.arguments
        if let flag = args.firstIndex(of: "--prefill-host"), args.indices.contains(flag + 1),
           let route = ViewerAddress.normalize(args[flag + 1]) {
            model.address = route
        }
        #endif
        _model = StateObject(wrappedValue: model)
    }

    var body: some View {
        Group {
            if model.phase == .hosts {
                if usesSidebar {
                    NavigationSplitView {
                        directory
                            .navigationTitle("Streetlight")
                            .navigationSplitViewColumnWidth(min: 300, ideal: 340)
                    } detail: {
                        NavigationStack { manualWorkspace.navigationTitle("Connect") }
                    }
                    .navigationSplitViewStyle(.balanced)
                } else {
                    NavigationStack {
                        directory
                            .navigationTitle("Streetlight")
                            .toolbar { settings }
                    }
                }
            } else {
                workspace
            }
        }
        .tint(Palette.amber)
        .preferredColorScheme(.dark)
        .task {
            ViewerFileWorkspace.purgePreviousStaging()
            model.recordDecoderCapabilities()
            model.reload()
        }
        .onChange(of: model.phase) { _, phase in
            if phase != .viewing { fullscreen = false; clipboard = false; chat = false; files = false; viewers = false; zoom = ViewerZoomRequest(mode: .fit) }
            if phase == .hosts { details = false }
            updateBrowser()
        }
        .onChange(of: scenePhase, initial: true) { _, phase in
            model.setForeground(phase == .active)
            if phase == .background, model.phase != .hosts { model.disconnect() }
            updateBrowser()
        }
        .confirmationDialog("Reset pairing on this device?", isPresented: $reset, titleVisibility: .visible) {
            Button("Reset pairing", role: .destructive) { model.resetTrust() }
        } message: {
            Text("This removes saved desktops and creates a new viewer identity. You’ll need to pair again.")
        }
        .onOpenURL { url in
            if model.phase == .hosts { pairingLink = PairingLink(url.absoluteString) }
        }
        .alert("Pair with this computer?", isPresented: Binding(get: { pairingLink != nil }, set: { if !$0 { pairingLink = nil } }), presenting: pairingLink) { link in
            Button("Pair") { dial(link.text) }
            Button("Cancel", role: .cancel) {}
        } message: { link in
            Text("The link is for “\(link.name)” at \(link.address). Only go on if you just opened it from your own computer’s code.")
        }
        .sheet(item: $editing) { entry in
            HostProfileEditor(host: entry) { alias, address in
                model.edit(entry, alias: alias, address: address)
            }
        }
        .fullScreenCover(item: $trackpad) { TrackpadScreen(host: $0) }
        .sheet(item: $diagnostics) { DiagnosticsPreview(report: $0) }
        .sheet(isPresented: $privacy) { ViewerPrivacy() }
        .sheet(isPresented: $clipboard, onDismiss: { model.closeClipboard() }) { clipboardSheet }
        .sheet(isPresented: $chat) { ViewerChatSheet(model: model, dismiss: { chat = false }) }
        .sheet(isPresented: $files) { ViewerFilesSheet(model: model, files: model.files, dismiss: { files = false }) }
        .sheet(isPresented: $viewers) {
            NavigationStack {
                ScrollView {
                    if let room = model.room {
                        ViewersList(room: room, message: model.roomMessage, answer: { model.answer($0, allow: $1) },
                                    give: { model.giveControl($0) }, askControl: { model.askControl() },
                                        askToPlay: { model.askToPlay() }, letPlay: { model.letPlay($0, $1) })
                            .padding(20)
                    }
                }
                .toolbar { Button("Done") { viewers = false } }
            }
        }
    }

    private var directory: some View {
        List {
            if !usesSidebar {
                Section("Manual connection") { manual }
            }
            Section("Saved desktops") {
                if let note = model.hostNote { Label(note, systemImage: "info.circle").font(.subheadline).foregroundStyle(Palette.muted) }
                if model.saved.isEmpty {
                    Text("Desktops you pair with appear here.").foregroundStyle(Palette.muted)
                }
                ForEach(model.saved) { entry in
                    Button { dial(entry.address, expected: entry.fingerprint) } label: {
                        hostRow(entry.title, address: entry.address, icon: "desktopcomputer")
                    }
                    .swipeActions(edge: .leading) {
                        Button("Trackpad", systemImage: "rectangle.and.hand.point.up.left") { trackpad = entry }.tint(Palette.amber)
                    }
                    .swipeActions {
                        Button("Forget", role: .destructive) { model.forget(entry) }
                    }
                    .contextMenu {
                        if entry.wakes { Button("Wake", systemImage: "power") { model.wake(entry) } }
                        Button("Test network", systemImage: "gauge.with.dots.needle.50percent") { model.testNetwork(entry) }
                        Button("Use as trackpad and keyboard", systemImage: "rectangle.and.hand.point.up.left") { trackpad = entry }
                        Button("Edit saved desktop", systemImage: "pencil") { editing = entry }
                        Button("Forget desktop", systemImage: "trash", role: .destructive) { model.forget(entry) }
                    }
                }
            }
            Section("Nearby") { discovery }
        }
        .scrollContentBackground(.hidden)
        .background(Palette.canvas)
        .toolbar { if usesSidebar { settings } }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if let issue = model.issue, !usesSidebar { failure(issue) }
        }
    }

    private var manualWorkspace: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                VStack(alignment: .leading, spacing: 8) {
                    Label("Desktop viewer", systemImage: "rectangle.on.rectangle")
                        .foregroundStyle(Palette.amber)
                        .font(.headline)
                    Text("Connect to a desktop").font(.largeTitle.weight(.semibold))
                    Text("Choose a saved or nearby desktop, or enter a network address. Sessions open in view-only mode.")
                        .foregroundStyle(Palette.muted)
                }
                manual.padding(18).background(Palette.chrome, in: RoundedRectangle(cornerRadius: 16))
                if let issue = model.issue { failure(issue) }
            }
            .frame(maxWidth: 560, alignment: .leading)
            .padding(24)
            .frame(maxWidth: .infinity, alignment: .center)
        }
        .background(Palette.canvas)
    }

    private var manual: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Host address")
                .font(.subheadline.weight(.medium))
                .accessibilityHidden(true)
            TextField("Host address", text: $model.address, prompt: Text("desktop.local"),
                      axis: typeSize.isAccessibilitySize ? .vertical : .horizontal)
                .lineLimit(1...4)
                .accessibilityIdentifier("hostAddress")
                .textContentType(.URL)
                .autocorrectionDisabled()
                .textInputAutocapitalization(.never)
                .submitLabel(.go)
                .focused($addressFocus)
                .onSubmit { dial(model.address) }
                .onKeyPress(.return) {
                    dial(model.address)
                    return .handled
                }
                .font(.body)
                .frame(minHeight: max(44, addressLineHeight))
                .contentShape(Rectangle())
            Button { dial(model.address) } label: {
                Group {
                    if typeSize.isAccessibilitySize { Text("Connect") }
                    else { Label("Connect", systemImage: "arrow.right") }
                }
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, minHeight: addressLineHeight + 10)
            }
            .buttonStyle(.borderedProminent)
            .foregroundStyle(Palette.canvas)
            .disabled(model.address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            .accessibilityIdentifier("connectHost")
            Text("On your first connection, allow Local Network access if iOS asks.")
                .font(.footnote).foregroundStyle(Palette.muted)
        }
    }

    @ViewBuilder private var discovery: some View {
        if !browse {
            Text("Streetlight uses Local Network access to find nearby desktops.")
                .font(.footnote).foregroundStyle(Palette.muted)
            Button {
                browse = true
                updateBrowser()
            } label: {
                Group {
                    if typeSize.isAccessibilitySize { Text("Find nearby desktops") }
                    else { Label("Find nearby desktops", systemImage: "wifi") }
                }
                .fixedSize(horizontal: false, vertical: true)
            }
        } else {
            switch nearby.status {
            case .denied:
                Text("Local Network access is off. Enable it for Streetlight in Settings.")
                    .foregroundStyle(Palette.muted)
                Button("Open Settings", systemImage: "gear") {
                    if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
                }
            case .unavailable:
                Text("Nearby discovery is unavailable. You can still enter an address manually.")
                Button("Try again") { nearby.stop(); updateBrowser() }
            case .searching, .idle:
                ProgressView("Finding nearby desktops")
            case .browsing:
                if nearby.entries.isEmpty { Text("No nearby desktops found.").foregroundStyle(Palette.muted) }
                ForEach(nearby.entries) { entry in
                    Button { dial(entry.address) } label: {
                        hostRow(entry.name, address: entry.address, icon: "dot.radiowaves.left.and.right")
                    }
                }
            }
            Button("Stop discovery") { browse = false; updateBrowser() }
        }
    }

    private func updateBrowser() {
        if browse && phaseAllowsDiscovery && scenePhase == .active { nearby.start() }
        else { nearby.stop() }
    }

    private var phaseAllowsDiscovery: Bool { model.phase == .hosts }

    private var settings: some ToolbarContent {
        ToolbarItem(placement: .primaryAction) {
            Menu("Settings", systemImage: "gearshape") {
                Button("Preview diagnostics", systemImage: "doc.text.magnifyingglass") {
                    diagnostics = ViewerDiagnostics(model)
                }
                Button("Privacy", systemImage: "hand.raised") { privacy = true }
                Button("Reset pairing…", systemImage: "key.slash", role: .destructive) { reset = true }
            }
        }
    }

    private func hostRow(_ title: String, address: String, icon: String) -> some View {
        let label = VStack(alignment: .leading, spacing: 4) {
            Text(title).foregroundStyle(.primary)
            Text(address).font(.caption.monospaced()).foregroundStyle(Palette.muted)
        }
        .fixedSize(horizontal: false, vertical: true)
        .multilineTextAlignment(.leading)
        return Group {
            if typeSize.isAccessibilitySize {
                label
            } else {
                Label { label } icon: {
                    Image(systemName: icon).foregroundStyle(Palette.amber)
                }
            }
        }
        .frame(minHeight: 44, alignment: .leading)
    }

    private func dial(_ address: String, expected: String? = nil) {
        addressFocus = false
        model.connect(address: address, expected: expected)
    }

    private var workspace: some View {
        GeometryReader { _ in
            VStack(spacing: 0) {
                if !fullscreen { sessionToolbar }
                ZStack(alignment: .topTrailing) {
                    Color.black
                    if let media = model.media {
                        ViewerSurface(media: media, format: model.format, zoom: zoom, model: model)
                            .id(ObjectIdentifier(media))
                            .accessibilityLabel("Remote desktop video")
                            // A file or folder dropped here from another app goes to the desktop (DESK-4).
                            .onDrop(of: model.canSendFiles ? [.item] : [], isTargeted: nil) { model.files.dropped($0) }
                    }
                    if model.touchControlsShown { TouchControls(model: model) }
                    if details, model.phase == .viewing, let health = model.network?.health {
                        StreamHealthOverlay(health: health).padding(.top, model.recording == nil ? 10 : 44).padding(.leading, 10)
                            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                    }
                    if model.phase == .viewing, model.microphoneOn {
                        MicrophoneMark().frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
                    }
                    if model.phase == .viewing, let recording = model.recording {
                        RecordingMark(status: recording).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                    } else if model.phase == .viewing, let note = model.recordingNote {
                        Text(note).font(.footnote).padding(10)
                            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 8)).padding(12)
                            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
                    }
                    if model.phase == .viewing, let room = model.room, room.inControl, !(room.asking.isEmpty && room.askingToPlay.isEmpty) {
                        // Someone asks the viewer in control: answer here without opening the list.
                        VStack(alignment: .leading, spacing: 8) {
                            ForEach(room.asking) { ask in ViewerAskRow(ask: ask) { model.answer($0, allow: $1) } }
                            ForEach(room.askingToPlay) { viewer in PlayAskRow(viewer: viewer) { model.letPlay($0, $1) } }
                        }
                        .padding(12)
                        .frame(maxWidth: 460)
                        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10))
                        .frame(maxHeight: .infinity, alignment: .top)
                        .padding(.top, 12)
                    }
                    if model.phase != .viewing {
                        stage
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                    } else if fullscreen {
                        Button("Exit fullscreen", systemImage: "arrow.down.right.and.arrow.up.left") { fullscreen = false }
                            .labelStyle(.iconOnly)
                            .frame(width: 48, height: 48)
                            .background(.regularMaterial, in: Circle())
                            .padding()
                            .frame(maxWidth: model.touchControlsShown ? .infinity : nil, alignment: .top) // clear of the triggers
                    }
                }
                if !fullscreen {
                    if model.controlArmed && model.trackpadAvailable { keyboardToolbar }
                    Rectangle().fill(Palette.border).frame(height: 1)
                    statusStrip
                }
            }
        }
        .background(Palette.canvas.ignoresSafeArea())
        .statusBarHidden(fullscreen)
    }

    private var sessionToolbar: some View {
        HStack(spacing: 8) {
            Text(model.host.isEmpty ? "Streetlight" : model.host)
                .font(.headline)
                .lineLimit(1)
                .accessibilityAddTraits(.isHeader)
            Spacer(minLength: 4)
            if model.phase == .viewing {
                if !model.controlArmed { pictureMenu }
                if !model.controlArmed && !model.apps.isEmpty { appsMenu }
                if model.controlAvailable {
                    Button(model.controlArmed ? "Pause control" : "Take control",
                           systemImage: model.controlArmed ? "pause.circle" : "cursorarrow.click.2") {
                        model.toggleControl()
                    }
                    .labelStyle(.iconOnly)
                    .frame(width: 44, height: 44)
                    .accessibilityIdentifier("controlToggle")
                }
                if model.audioStatus != .unavailable {
                    Button(model.audioStatus.listening ? "Mute audio" : "Listen to desktop audio",
                           systemImage: model.audioStatus.listening ? "speaker.wave.2" : "speaker.slash") {
                        model.pauseControl()
                        model.toggleAudio()
                    }
                    .labelStyle(.iconOnly)
                    .frame(width: 44, height: 44)
                    .accessibilityIdentifier("audioToggle")
                }
                auxiliaryActions
                if model.microphoneOffered || model.microphoneOn {
                    Button(model.microphoneOn ? "Turn microphone off" : "Turn microphone on", systemImage: model.microphoneOn ? "mic.fill" : "mic.slash") {
                        model.toggleMicrophone()
                    }
                    .labelStyle(.iconOnly)
                    .frame(width: 44, height: 44)
                    .foregroundStyle(model.microphoneOn ? Color.red : Color.primary)
                    .disabled(model.microphoneBusy)
                    .accessibilityIdentifier("microphone")
                }
                Button(model.recording == nil ? "Record" : "Stop recording", systemImage: model.recording == nil ? "record.circle" : "stop.circle") {
                    model.pauseControl()
                    model.toggleRecording()
                }
                .labelStyle(.iconOnly)
                .frame(width: 44, height: 44)
                .foregroundStyle(model.recording == nil ? Color.primary : Color.red)
                .accessibilityIdentifier("record")
                if model.room != nil {
                    Button("Viewers", systemImage: (model.room?.viewers.count ?? 0) > 1 ? "person.2.fill" : "person.2") {
                        model.pauseControl()
                        viewers = true
                    }
                    .labelStyle(.iconOnly)
                    .frame(width: 44, height: 44)
                    .accessibilityIdentifier("viewers")
                }
                Button("Fullscreen", systemImage: "arrow.up.left.and.arrow.down.right") {
                    if !model.touchControlsShown { model.pauseControl() }
                    fullscreen = true
                }
                .labelStyle(.iconOnly)
                .frame(width: 44, height: 44)
            }
            Button(model.phase == .viewing ? "Disconnect" : "Cancel", systemImage: "xmark.circle") {
                model.disconnect()
            }
            .labelStyle(.iconOnly)
            .frame(width: 44, height: 44)
            .accessibilityIdentifier("endSession")
        }
        .padding(.horizontal, 16)
        .background(Palette.chrome)
    }

    @ViewBuilder private var auxiliaryActions: some View {
        let clipboardAvailable = model.clipboardReadable || model.clipboardWritable
        let filesAvailable = model.canSendFiles || model.canReceiveFiles
        let count = [clipboardAvailable, model.chatAvailable, filesAvailable].filter { $0 }.count
        if count > 1 {
            if !model.controlArmed {
                Menu("Session tools", systemImage: "ellipsis.circle") {
                    if clipboardAvailable { clipboardAction }
                    if model.chatAvailable { chatAction }
                    if filesAvailable { filesAction }
                }
                .labelStyle(.iconOnly)
                .frame(width: 44, height: 44)
            }
        } else if clipboardAvailable {
            clipboardAction.labelStyle(.iconOnly).frame(width: 44, height: 44)
        } else if model.chatAvailable {
            chatAction.labelStyle(.iconOnly).frame(width: 44, height: 44)
        } else if filesAvailable {
            filesAction.labelStyle(.iconOnly).frame(width: 44, height: 44)
        }
    }

    private var filesAction: some View {
        Button("Files", systemImage: "folder") {
            model.pauseControl()
            files = true
        }
        .accessibilityIdentifier("openFileExchange")
    }

    private var clipboardAction: some View {
        Button("Clipboard", systemImage: "list.clipboard") {
            model.pauseControl()
            clipboard = true
        }
        .accessibilityIdentifier("desktopClipboard")
    }

    private var chatAction: some View {
        Button("Session chat", systemImage: "bubble.left.and.bubble.right") {
            model.pauseControl()
            chat = true
        }
        .accessibilityIdentifier("openChat")
    }

    private var clipboardSheet: some View {
        NavigationStack {
            List {
                if model.clipboardReadable {
                    Button(model.hasRichClipboard ? "Copy the desktop's clipboard" : "Copy desktop text", systemImage: "doc.on.doc") {
                        model.copyFromDesktop()
                    }
                    .disabled(model.clipboardBusy)
                }
                if model.clipboardWritable {
                    Section {
                        Group {
                            if model.hasRichClipboard {
                                PasteButton(supportedContentTypes: ClipContent.pasteTypes) { providers in
                                    Task { @MainActor in if clipboard { model.pasteToDesktop(providers) } }
                                }
                            } else {
                                PasteButton(payloadType: String.self) { values in
                                    if clipboard { model.pasteToDesktop(values) }
                                }
                            }
                        }
                            .disabled(model.clipboardBusy)
                            .accessibilityIdentifier("pasteToDesktop")
                    } footer: {
                        Text(model.hasRichClipboard
                             ? "Paste sends one item, text, formatted text or a picture, to the desktop clipboard. It does not type into the desktop."
                             : "Paste sends one plain-text item to the desktop clipboard. It does not type into the desktop.")
                    }
                }
                if !model.clipboardReadable && !model.clipboardWritable {
                    Text("The desktop is no longer granting clipboard access.")
                        .accessibilityIdentifier("clipboardDenied")
                }
                if model.clipboardBusy { ProgressView(model.hasRichClipboard ? "Transferring" : "Transferring text") }
                if let message = model.clipboardMessage {
                    Text(message).accessibilityIdentifier("clipboardResult")
                }
            }
            .navigationTitle("Clipboard")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { Button("Done") { clipboard = false } }
        }
    }

    private var stage: some View {
        ScrollView {
            VStack(spacing: 18) {
                if model.phase == .pairing {
                    Image(systemName: "lock.shield").font(.largeTitle).foregroundStyle(Palette.amber)
                    Text("Pair this device").font(.title2.bold()).accessibilityAddTraits(.isHeader)
                    if let route = model.activeRoute {
                        Text(route).font(.subheadline.monospaced()).textSelection(.enabled)
                            .accessibilityIdentifier("pairingRoute")
                    }
                    Text("Enter this PIN in Streetlight on the desktop, then choose whether to remember this device or allow it once.")
                        .foregroundStyle(Palette.muted)
                    Text(model.pin)
                        .font(.system(.largeTitle, design: .monospaced, weight: .semibold))
                        .tracking(10)
                        .accessibilityLabel(model.pin.map(String.init).joined(separator: " "))
                        .accessibilityIdentifier("pairingPIN")
                        .padding(18)
                        .background(Palette.chrome, in: RoundedRectangle(cornerRadius: 12))
                    ProgressView("Waiting for desktop approval").font(.footnote)
                } else if model.phase == .reconnecting {
                    ProgressView("Reconnecting to the verified desktop")
                } else if model.phase == .busy {
                    // Another viewer has the desktop (DESK-6).
                    Image(systemName: "person.2").font(.largeTitle).foregroundStyle(Palette.amber)
                    Text("Someone is using this desktop").font(.title2.bold()).accessibilityAddTraits(.isHeader)
                    Text("You can ask them to let you watch: they're asked on their screen, and can later hand you control.")
                        .foregroundStyle(Palette.muted)
                    Button("Ask to watch") { model.askToWatch() }
                        .buttonStyle(.borderedProminent)
                        .accessibilityIdentifier("askToWatch")
                } else if model.phase == .asking {
                    ProgressView("Waiting for the viewer in control to answer")
                } else {
                    ProgressView(model.phase == .connecting ? "Connecting to desktop" : "Starting video")
                }
            }
            .multilineTextAlignment(.center)
            .padding(24)
            .frame(maxWidth: 420)
            .frame(maxWidth: .infinity)
        }
    }

    private var statusStrip: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let message = model.lockMessage {
                Label(message, systemImage: "lock.fill")
                    .font(.subheadline)
                    .padding(.top, 8)
                    .padding(.horizontal, 16)
                    .accessibilityIdentifier("lockMessage")
            }
            if let notice = model.pictureNotice {
                Label(notice, systemImage: "info.circle")
                    .font(.footnote)
                    .padding(.top, 8)
                    .padding(.horizontal, 16)
            }
            if let notice = model.codecNotice {
                Label(notice, systemImage: "info.circle")
                    .font(.footnote)
                    .padding(.top, 8)
                    .padding(.horizontal, 16)
                    .accessibilityIdentifier("codecNotice")
            }
            if let notice = model.motionNotice {
                Label(notice, systemImage: "info.circle")
                    .font(.footnote)
                    .padding(.top, 8)
                    .padding(.horizontal, 16)
                    .accessibilityIdentifier("motionNotice")
            }
            if details, let format = model.format {
                VStack(alignment: .leading, spacing: 5) {
                    Text("\(model.codec.label) SDR · \(format.width)×\(format.height) · \(format.fps) fps negotiated")
                        .accessibilityIdentifier("negotiatedVideoFormat")
                    if let first = model.firstFrameMS { Text("First picture \(first) ms from connect") }
                    if let frames = model.presented {
                        Text("\(frames) frames presented")
                            .accessibilityIdentifier("presentedFrames")
                    }
                    Text("\(model.decodeErrors) decoder errors").accessibilityIdentifier("decodeErrors")
                    Text("Requested bitrate \(model.requestedBitrate) kbps")
                        .accessibilityIdentifier("pictureBitrate")
                    Text(audioStatusText).accessibilityIdentifier("audioStatus")
                    Button("Preview diagnostics", systemImage: "doc.text.magnifyingglass") {
                        model.pauseControl()
                        diagnostics = ViewerDiagnostics(model)
                    }
                    .frame(minHeight: 44)
                }
                .font(.footnote.monospacedDigit())
                .foregroundStyle(Palette.muted)
                .padding(.top, 10)
                .padding(.horizontal, 16)
            }
            ViewThatFits(in: .horizontal) {
                HStack { sessionStatus; Spacer(minLength: 4); statusButton }
                VStack(alignment: .leading, spacing: 0) { sessionStatus; statusButton }
            }
            .padding(.horizontal, 16)
        }
        .background(Palette.chrome)
    }

    private var appsMenu: some View {
        Button("Apps", systemImage: "square.grid.2x2") {
            model.pauseControl()
            launcher = true
        }
        .labelStyle(.iconOnly)
        .frame(width: 44, height: 44)
        .accessibilityIdentifier("appsMenu")
        .popover(isPresented: $launcher) {
            AppLauncher(apps: model.apps, artwork: model.artwork, running: model.runningApp,
                        game: model.hostGame, quit: { model.quitGame() }, choices: model.gameChoices) { app in
                launcher = false
                model.launch(app)
            }
            .onAppear { model.refreshGame() }
        }
    }

    private var pictureMenu: some View {
        Menu("Picture and displays", systemImage: "display") {
            if let list = model.displayList, !list.displays.isEmpty {
                Picker("Display", selection: Binding(get: { model.displayTarget }, set: { target in
                    if let target { model.selectDisplay(target) }
                })) {
                    ForEach(list.displays) { display in
                        Text(display.name).tag(Optional(RemoteDisplayTarget.display(display.id)))
                    }
                    if list.allowsAll {
                        Text("All displays").tag(Optional(RemoteDisplayTarget.all))
                    }
                }
            }
            Picker("Picture quality", selection: Binding(get: { model.quality }, set: model.selectQuality)) {
                ForEach(ViewerQuality.allCases, id: \.self) { quality in
                    switch quality {
                    case .economy: Text("Economy").tag(quality)
                    case .balanced: Text("Balanced").tag(quality)
                    case .sharp: Text("Sharp").tag(quality)
                    }
                }
            }
            Picker("Frames", selection: $model.pacing) {
                ForEach(FramePacing.allCases) { Text($0.label).tag($0) }
            }
            .pickerStyle(.menu)
            .accessibilityIdentifier("framePacing")
            if model.canTouchPlay {
                Toggle("On-screen controller", isOn: $model.touchControls).accessibilityIdentifier("touchControlsToggle")
                Button("Change the on-screen controller…") { model.editTouch(true) }.accessibilityIdentifier("editTouchControls")
            }
            if model.canChooseHighMotion {
                Button(model.pictureMode == .standard ? "Try 1080p at 60 fps (restarts video)" : "Use standard playback (restarts video)") {
                    model.selectPictureMode(model.pictureMode == .standard ? .highMotion : .standard)
                }
                .accessibilityIdentifier("motionMode")
            }
            if model.canChooseOwnMonitor {
                Button(model.ownMonitor ? "Show the host’s screens (restarts video)" : "Give the desktop a screen of its own (restarts video)") {
                    model.selectOwnMonitor(!model.ownMonitor)
                }
                .accessibilityIdentifier("ownMonitor")
            }
            if model.canChoosePrivacy {
                Picker("Privacy screen (restarts video)", selection: Binding(get: { model.privacy }, set: model.selectPrivacy)) {
                    ForEach(PrivacyScreen.allCases) { Text($0.label).tag($0) }
                }
                .pickerStyle(.menu)
                .accessibilityIdentifier("privacyScreen")
            }
            if model.canChooseHEVC && model.codec != .sharp {
                Button(model.codec == .h264 ? "Try HEVC (restarts video)" : "Use H.264 (restarts video)") {
                    model.selectCodec(model.codec == .h264 ? .hevc : .h264)
                }
                .accessibilityIdentifier("changeVideoCodec")
            }
            if model.canChooseSharp {
                // Full colour detail for text, from the host's CPU: up to 1440p60 or 4K30 (DESK-5).
                Button(model.codec == .sharp ? "Use standard video (restarts video)" : "Sharp text (restarts video)") {
                    model.selectCodec(model.codec == .sharp ? .h264 : .sharp)
                }
                .accessibilityIdentifier("sharpText")
            }
            if model.grant?.control == true && model.trackpadAvailable && model.directTouchAvailable {
                Menu("Input mode", systemImage: "hand.tap") {
                    Button {
                        model.selectInputMode(.trackpad)
                    } label: {
                        Label("Trackpad", systemImage: model.inputMode == .trackpad ? "checkmark" : "cursorarrow")
                    }
                    Button {
                        model.selectInputMode(.directTouch)
                    } label: {
                        Label("Direct touch", systemImage: model.inputMode == .directTouch ? "checkmark" : "hand.tap")
                    }
                }
            }
            Button("Fit picture", systemImage: "arrow.down.right.and.arrow.up.left") {
                zoom = ViewerZoomRequest(mode: .fit)
            }
            Button("Actual pixels", systemImage: "viewfinder") {
                zoom = ViewerZoomRequest(mode: .pixels)
            }
        }
        .labelStyle(.iconOnly)
        .frame(width: 44, height: 44)
        .accessibilityIdentifier("pictureMenu")
    }

    private var sessionStatus: some View {
        HStack(spacing: 10) {
            Label(model.phase == .viewing ? "Connected" : model.phase == .reconnecting ? "Reconnecting" : "Pending",
                  systemImage: model.phase == .viewing ? "checkmark.circle.fill" : "clock")
                .accessibilityIdentifier("sessionStatus")
            Text(model.controlArmed ? "Controlling" : model.playsAlong ? "Playing" : "View only")
                .foregroundStyle(Palette.amber).accessibilityIdentifier("controlMode")
            if model.inputMode == .directTouch {
                Image(systemName: "hand.tap").accessibilityLabel("Direct touch").accessibilityIdentifier("directTouchSelected")
            }
        }
        .font(.subheadline.weight(.medium))
        .frame(minHeight: 44)
    }

    private var keyboardToolbar: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 8) {
                if model.typesText {
                    Button(model.typing ? "Hide keyboard" : "Keyboard",
                           systemImage: model.typing ? "keyboard.chevron.compact.down" : "keyboard") { model.setTyping(!model.typing) }
                        .labelStyle(.iconOnly)
                        .accessibilityIdentifier("remoteKeyboard")
                        .frame(minWidth: 44, minHeight: 44)
                }
                if model.takesPen && UIDevice.current.userInterfaceIdiom == .pad {
                    Button("Eraser", systemImage: "eraser") { model.erasing.toggle() }
                        .labelStyle(.iconOnly)
                        .accessibilityIdentifier("pencilEraser")
                        .accessibilityValue(model.erasing ? "On" : "Off")
                        .frame(minWidth: 44, minHeight: 44)
                        .background(model.erasing ? Palette.amber.opacity(0.2) : .clear, in: RoundedRectangle(cornerRadius: 8))
                }
                ForEach([("Esc", UInt16(1)), ("Tab", 15), ("←", 105), ("↑", 103), ("↓", 108), ("→", 106)], id: \.1) { title, code in
                    Button(title) { model.shortcut(code) }
                        .accessibilityLabel(code == 1 ? "Remote Escape" : "Remote \(title)")
                        .accessibilityIdentifier(code == 1 ? "remoteEscape" : "remoteKey\(code)")
                        .frame(minWidth: 44, minHeight: 44)
                }
                ForEach([("Ctrl", UInt16(29)), ("Shift", 42), ("Alt", 56), ("⌘", 125)], id: \.1) { title, code in
                    let pressed = model.heldKeys.contains(code)
                    Button(title) { model.key(code, down: !pressed) }
                        .accessibilityIdentifier("remoteModifier\(code)")
                        .accessibilityValue(pressed ? "Pressed" : "Released")
                        .frame(minWidth: 44, minHeight: 44)
                        .background(pressed ? Palette.amber.opacity(0.2) : .clear, in: RoundedRectangle(cornerRadius: 8))
                }
            }
            .buttonStyle(.bordered)
            .padding(.horizontal, 16)
        }
        .background(Palette.chrome)
    }

    private var audioStatusText: LocalizedStringKey {
        switch model.audioStatus {
        case .unavailable: "Audio unavailable"
        case .muted: "Audio muted"
        case .starting: "Starting audio"
        case .waiting: "Waiting for audio"
        case .silent: "Audio silent"
        case .playing: "Audio playing"
        case .interrupted: "Audio interrupted"
        case .routeDisconnected: "Audio paused · output disconnected"
        case .failed: "Audio output failed"
        }
    }

    @ViewBuilder private var statusButton: some View {
        if model.phase == .viewing {
            Button(details ? "Hide details" : "Stream details", systemImage: "waveform.path") { details.toggle() }
                .font(.subheadline)
                .frame(minHeight: 44)
                .accessibilityIdentifier("streamDetails")
        }
    }

    private func failure(_ issue: String) -> some View {
        Label(issue, systemImage: "exclamationmark.circle")
            .font(.subheadline)
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Palette.chrome)
            .accessibilityIdentifier("connectionIssue")
    }
}

private struct HostProfileEditor: View {
    @Environment(\.dismiss) private var dismiss
    let host: SavedViewerHost
    let save: (String, String) -> Bool
    @State private var alias: String
    @State private var address: String
    @State private var invalid = false

    init(host: SavedViewerHost, save: @escaping (String, String) -> Bool) {
        self.host = host
        self.save = save
        _alias = State(initialValue: host.display_name ?? "")
        _address = State(initialValue: host.preferred_addr ?? "")
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Alias", text: $alias, prompt: Text(host.name))
                        .accessibilityLabel("Alias")
                        .accessibilityIdentifier("profileAlias")
                    TextField("Preferred address", text: $address, prompt: Text(host.last_addr))
                        .accessibilityLabel("Preferred address")
                        .autocorrectionDisabled()
                        .textInputAutocapitalization(.never)
                } footer: {
                    Text("Leave the address blank to use the last verified address. Editing a profile does not change the desktop’s verified identity.")
                }
                if invalid { Text("Check the alias length and address format.").foregroundStyle(.red) }
            }
            .navigationTitle("Edit saved desktop")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") {
                        if save(alias, address) { dismiss() } else { invalid = true }
                    }
                }
            }
        }
    }
}

