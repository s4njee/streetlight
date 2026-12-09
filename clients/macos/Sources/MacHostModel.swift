import AppKit
import Combine
import ServiceManagement
import SwiftUI
import VideoToolbox

@MainActor
final class MacHostModel: ObservableObject {
    @Published var displayID: CGDirectDisplayID = 0
    @Published var shareAll = false
    @Published var audio = true
    @Published var allowControl = false { didSet { bridge?.setInputAllowed(allowControl && MacPermissions.canControl) } }
    @Published var pin = ""
    @Published var rememberDevice = true
    @Published var guestChat = false
    @Published private(set) var displays: [MacDisplay] = []
    @Published private(set) var sharing = false
    @Published private(set) var changing = false
    @Published private(set) var canCapture = false
    @Published private(set) var canControl = false
    @Published private(set) var status: HostStatus?
    @Published private(set) var notice: String?
    @Published private(set) var administrationActive = NSApplication.shared.isActive
    @Published private(set) var opensAtLogin = SMAppService.mainApp.status == .enabled

    private let worker = DispatchQueue(label: "dev.streetlight.host-lifecycle", qos: .userInitiated)
    private var bridge: MacHostBridge?
    private var observe: [AnyCancellable] = []
    private var shouldClose = false
    private static let localEventMonitor = NSEvent.addLocalMonitorForEvents(
        matching: [.keyDown, .keyUp, .flagsChanged, .leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp,
                   .otherMouseDown, .otherMouseUp, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged, .scrollWheel]
    ) { event in MacHostInput.isRelayed(event) ? nil : event }

    init() {
        _ = Self.localEventMonitor
        refreshPermissions()
        refreshDisplays()
        let center = NSWorkspace.shared.notificationCenter
        for name in [NSWorkspace.sessionDidResignActiveNotification, NSWorkspace.willSleepNotification,
                     NSWorkspace.screensDidSleepNotification, NSWorkspace.willPowerOffNotification] {
            observe.append(center.publisher(for: name).receive(on: DispatchQueue.main).sink { [weak self] _ in
                self?.stop("Sharing stopped when the Mac session became inactive.")
            })
        }
        // Also stop on the lock event. Capture and input have separate fail-closed
        // console/permission checks even if this notification is unavailable.
        observe.append(DistributedNotificationCenter.default.publisher(for: .init("com.apple.screenIsLocked"))
            .receive(on: DispatchQueue.main).sink { [weak self] _ in self?.stop("Sharing stopped because the screen locked.") })
        observe.append(NotificationCenter.default.publisher(for: NSApplication.didChangeScreenParametersNotification)
            .receive(on: DispatchQueue.main).sink { [weak self] _ in
                guard let self else { return }
                if self.sharing { self.stop("The display configuration changed. Select a display and share again.") }
                self.refreshDisplays()
            })
        for transition in [NSApplication.didBecomeActiveNotification, NSApplication.didResignActiveNotification] {
            observe.append(NotificationCenter.default.publisher(for: transition).sink { [weak self] _ in
                MainActor.assumeIsolated { self?.syncAdministration() }
            })
        }
    }

    private func syncAdministration() {
        administrationActive = NSApplication.shared.isActive
        bridge?.setAdministrativeUI(administrationActive)
    }

    func refreshDisplays() {
        displays = NSScreen.screens.compactMap { screen in
            guard let id = (screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value else { return nil }
            guard CGDisplayIsActive(id) != 0 else { return nil }
            return MacDisplay(id: id, name: screen.localizedName)
        }
        if !displays.contains(where: { $0.id == displayID }) { displayID = displays.first?.id ?? 0 }
    }

    func refreshPermissions() {
        canCapture = CGPreflightScreenCaptureAccess()
        canControl = CGPreflightPostEventAccess()
        opensAtLogin = SMAppService.mainApp.status == .enabled
    }

    func requestCapture() {
        _ = CGRequestScreenCaptureAccess()
        refreshPermissions()
        if !canCapture { notice = "Allow Streetlight in Screen & System Audio Recording in System Settings, then reopen it if macOS asks." }
    }

    func requestControl() {
        _ = CGRequestPostEventAccess()
        refreshPermissions()
        if !canControl { notice = "Allow Streetlight in Accessibility in System Settings to enable remote control." }
    }

    func start() {
        guard !sharing && !changing, let display = displays.first(where: { $0.id == displayID }) else { return }
        guard MacPermissions.canView else { notice = "An unlocked desktop and screen recording permission are required."; return }
        shouldClose = false
        changing = true
        notice = nil
        pin = ""
        let shared = [display] + (shareAll ? displays.filter { $0.id != display.id } : [])
        let candidate = MacHostBridge(source: .displays(shared))
        bridge = candidate
        candidate.setAdministrativeUI(administrationActive)
        candidate.setInputAllowed(allowControl && MacPermissions.canControl)
        let hostName = Host.current().localizedName ?? "Streetlight Mac"
        let hevc = HostCapture.canHardwareEncodeHEVC()
        let directory = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Streetlight/Host", isDirectory: true)
        let systemAudio = audio
        worker.async { [weak self] in
            let result = Result { try candidate.open(name: hostName, audio: systemAudio, hevc: hevc, directory: directory) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.bridge === candidate, !self.shouldClose else { return }
                self.changing = false
                switch result {
                case .success: self.sharing = true; self.tick()
                case let .failure(error): self.notice = error.localizedDescription; self.bridge = nil
                }
            }
        }
    }

    func stop(_ reason: String? = nil, onFinished: (() -> Void)? = nil) {
        guard let bridge else {
            if changing, let onFinished { worker.async { DispatchQueue.main.async { onFinished() } } }
            else { onFinished?() }
            return
        }
        shouldClose = true
        bridge.disable()
        self.bridge = nil
        sharing = false
        changing = true
        allowControl = false
        status = nil
        pin = ""
        if let reason { notice = reason }
        worker.async { [weak self] in
            bridge.close()
            DispatchQueue.main.async { [weak self] in
                self?.changing = false
                onFinished?()
            }
        }
    }

    func prepareToQuit(onFinished: @escaping () -> Void) -> Bool {
        guard changing || sharing else { return false }
        stop(onFinished: onFinished)
        return true
    }

    func tick() {
        refreshPermissions()
        guard sharing, let bridge else { return }
        if !MacPermissions.canView { stop("Screen sharing is no longer permitted."); return }
        if let issue = bridge.healthFailure { stop(issue); return }
        if allowControl && !canControl { allowControl = false }
        let next = bridge.status()
        if status?.pending?.owner != next?.pending?.owner {
            pin = ""
            rememberDevice = true
            guestChat = false
        }
        status = next
    }

    func answer(_ accepted: Bool) {
        guard let pending = status?.pending, let bridge else { return }
        if !bridge.respond(pending.owner, pin: accepted ? pin : nil, remember: rememberDevice, guestChat: guestChat) {
            notice = "That request is no longer waiting for approval."
        }
        pin = ""
        tick()
    }

    var validPin: Bool { pin.utf8.count == 4 && pin.utf8.allSatisfy { (48...57).contains($0) } }

    func setDevice(_ device: HostStatus.Device, rules: AccessFlags?) {
        if bridge?.setPolicy(device.fingerprint, rules: rules) != true { notice = "Could not update that paired device." }
        tick()
    }

    func disconnectViewer() { bridge?.disconnectViewer(); tick() }

    func chat(room: String, action: Any) -> HostChatReply? {
        guard status?.chat_room == room else { return .closed }
        let reply = bridge?.chat(room: room, action: action)
        if case .closed? = reply { tick() }
        return reply
    }

    func files(room: String) -> HostFileSession? {
        guard status?.files_room == room else { return nil }
        return bridge?.files(room: room)
    }

    func pickFileLocation(destination: Bool) async -> URL? {
        guard let bridge, sharing else { return nil }
        bridge.setFilePanel(true)
        defer { bridge.setFilePanel(false) }
        let panel = NSOpenPanel()
        panel.canChooseFiles = !destination
        panel.canChooseDirectories = true
        panel.canCreateDirectories = destination
        panel.allowsMultipleSelection = false
        panel.resolvesAliases = false
        panel.prompt = destination ? "Choose folder" : "Offer item"
        panel.message = destination ? "Choose where to save the approved item." : "Choose one file or folder to offer to this viewer."
        return await withCheckedContinuation { continuation in
            let complete: (NSApplication.ModalResponse) -> Void = { response in
                continuation.resume(returning: response == .OK ? panel.url : nil)
            }
            if let window = NSApp.keyWindow { panel.beginSheetModal(for: window, completionHandler: complete) }
            else { panel.begin(completionHandler: complete) }
        }
    }

    func setOpensAtLogin(_ enabled: Bool) {
        do {
            if enabled { try SMAppService.mainApp.register() }
            else { try SMAppService.mainApp.unregister() }
            if SMAppService.mainApp.status == .requiresApproval { notice = "Approve Streetlight in Login Items & Extensions." }
        } catch { notice = error.localizedDescription }
        refreshPermissions()
    }
}

struct MacHostWindow: View {
    @ObservedObject var host: MacHostModel
    private let poll = Timer.publish(every: 0.5, on: .main, in: .common).autoconnect()

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Image(systemName: "rectangle.connected.to.line.below").foregroundStyle(Chrome.amber)
                Text("Share this Mac").font(.system(size: 13, weight: .semibold))
                Spacer()
                if host.changing { ProgressView().controlSize(.small) }
                if host.sharing {
                    Button("Stop sharing") { host.stop() }.buttonStyle(ChromeButton(prominent: true))
                } else {
                    Button("Start sharing") { host.start() }.buttonStyle(ChromeButton(prominent: true))
                        .disabled(!host.canCapture || host.changing || host.displays.isEmpty)
                }
            }.padding(.horizontal, 15).frame(height: 52).background(Chrome.toolbar)
            Rectangle().fill(Chrome.rule).frame(height: 1)
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    Text("Share your signed-in desktop").font(.system(size: 23, weight: .semibold))
                    Text("Choose the default display and which screens viewers may select. Nothing is streamed until you start sharing and a paired viewer connects.")
                        .font(.system(size: 13)).foregroundStyle(Chrome.muted)
                    VStack(alignment: .leading, spacing: 13) {
                        Picker("Display", selection: $host.displayID) {
                            ForEach(host.displays) { display in Text(display.name).tag(display.id) }
                        }.disabled(host.sharing || host.changing)
                        if host.displays.count > 1 {
                            Toggle("Let viewers select any connected display", isOn: $host.shareAll).disabled(host.sharing || host.changing)
                                .help("Also allows paired viewers to see all connected displays at once.")
                        }
                        Toggle("Share system audio", isOn: $host.audio).disabled(host.sharing || host.changing)
                        Toggle("Allow keyboard and mouse control", isOn: $host.allowControl).disabled(!host.canControl)
                        if host.allowControl && host.administrationActive {
                            Text("Remote input is paused while Streetlight is active.")
                                .font(.caption).foregroundStyle(Chrome.muted)
                        }
                        Toggle("Open Streetlight at sign-in", isOn: Binding(get: { host.opensAtLogin }, set: { host.setOpensAtLogin($0) }))
                            .help("Only opens the app. Sharing stays off until you enable it.")
                        if !host.canCapture { Button("Allow screen recording…") { host.requestCapture() }.buttonStyle(ChromeButton()) }
                        if !host.canControl { Button("Allow input control…") { host.requestControl() }.buttonStyle(ChromeButton()) }
                    }.padding(14).frame(maxWidth: .infinity, alignment: .leading)
                        .background(Chrome.elevated, in: RoundedRectangle(cornerRadius: 8))
                    if let p = host.status?.pending {
                        VStack(alignment: .leading, spacing: 10) {
                            Text("Pair \(p.client_name)?").font(.headline)
                            Text("Enter the four digits shown on the viewer you want to approve.").foregroundStyle(Chrome.muted)
                            Toggle("Remember this device", isOn: $host.rememberDevice)
                            if !host.rememberDevice {
                                Text("Pair once for this connection with view-only access.").foregroundStyle(Chrome.muted)
                                Toggle("Allow chat for this connection", isOn: $host.guestChat)
                            }
                            HStack {
                                TextField("Four-digit PIN", text: $host.pin).textFieldStyle(.roundedBorder)
                                    .onSubmit { if host.validPin { host.answer(true) } }
                                Button("Deny") { host.answer(false) }.buttonStyle(ChromeButton())
                                Button("Pair") { host.answer(true) }.buttonStyle(ChromeButton(prominent: true)).disabled(!host.validPin)
                            }
                        }.padding(14).background(Chrome.amber.opacity(0.10), in: RoundedRectangle(cornerRadius: 8))
                    }
                    if let client = host.status?.client, let format = host.status?.format {
                        Label("\(client) · \(format.label)", systemImage: "display").font(.system(size: 12))
                        Text(host.status?.access?.control == true ? "Keyboard and mouse allowed" : "View only")
                            .font(.system(size: 11)).foregroundStyle(Chrome.muted)
                        Text(format.audio && host.status?.audio_packets == 0 ? "Waiting for system audio" : (format.audio ? "Stereo system audio" : "System audio off"))
                            .font(.system(size: 11)).foregroundStyle(Chrome.muted)
                        Button("Disconnect viewer") { host.disconnectViewer() }.buttonStyle(ChromeButton())
                        if let room = host.status?.chat_room {
                            HostSessionChat(room: room) { host.chat(room: room, action: $0) }.id(room)
                        }
                        if let room = host.status?.files_room {
                            HostSessionFiles(host: host, room: room).id(room)
                        }
                    }
                    if let devices = host.status?.devices, !devices.isEmpty {
                        DisclosureGroup("Paired devices") {
                            ForEach(devices) { device in
                                VStack(alignment: .leading, spacing: 6) {
                                    HStack {
                                        Text(device.name).font(.system(size: 12, weight: .semibold))
                                        Spacer()
                                        Button("Revoke", role: .destructive) { host.setDevice(device, rules: nil) }
                                    }
                                    Toggle("View", isOn: policy(device, \.view))
                                    Toggle("Keyboard and mouse", isOn: policy(device, \.control)).disabled(!device.permissions.view)
                                    Toggle("Audio", isOn: policy(device, \.audio)).disabled(!device.permissions.view)
                                    Toggle("Chat", isOn: policy(device, \.chat)).disabled(!device.permissions.view)
                                    if host.status?.files_available == true {
                                        Toggle("Offer Mac files to this viewer", isOn: policy(device, \.fileSend))
                                            .disabled(!device.permissions.view)
                                            .help("New file grants apply when the viewer starts a new stream.")
                                        Toggle("Accept file requests from this viewer", isOn: policy(device, \.fileReceive))
                                            .disabled(!device.permissions.view)
                                            .help("Each request still needs a local destination and approval.")
                                    }
                                    if host.status?.clipboard_available == true {
                                        Toggle("Read host clipboard", isOn: policy(device, \.clipboardRead))
                                            .disabled(!device.permissions.view)
                                        Toggle("Write host clipboard", isOn: policy(device, \.clipboardWrite))
                                            .disabled(!device.permissions.view)
                                    }
                                }.padding(.vertical, 8)
                            }
                        }
                    }
                    if let notice = host.notice { Label(notice, systemImage: "info.circle").font(.system(size: 12)).foregroundStyle(Chrome.amberText) }
                }.padding(24).frame(maxWidth: 570, alignment: .leading).frame(maxWidth: .infinity, alignment: .center)
            }
            Rectangle().fill(Chrome.rule).frame(height: 1)
            HStack {
                Circle().fill(host.sharing ? Chrome.success : Chrome.muted).frame(width: 6, height: 6)
                Text(host.sharing ? "Sharing enabled · UDP \(host.status?.port ?? 47800)" : "Not sharing")
                Spacer()
                Text(host.sharing && host.allowControl ? "Control allowed" : "View only").foregroundStyle(Chrome.muted)
            }.font(.system(size: 11)).padding(.horizontal, 14).frame(height: 27).background(Chrome.toolbar)
        }
        .background(Chrome.app).foregroundStyle(Chrome.text).tint(Chrome.amber)
        .onAppear { host.refreshPermissions(); host.refreshDisplays() }
        .onReceive(poll) { _ in host.tick() }
        .onDisappear { host.stop() }
    }

    private func policy(_ device: HostStatus.Device, _ field: WritableKeyPath<AccessFlags, Bool>) -> Binding<Bool> {
        Binding(get: { device.permissions[keyPath: field] }, set: { value in
            var rules = device.permissions
            rules[keyPath: field] = value
            host.setDevice(device, rules: rules)
        })
    }
}
