import SwiftUI
import UIKit

/// This device as a trackpad and keyboard for a saved desktop, with no picture (DESK-14).
@MainActor
final class TrackpadModel: ObservableObject {
    enum State: Equatable { case connecting, live, ended(String) }

    let host: SavedViewerHost
    @Published private(set) var state = State.connecting
    @Published private(set) var held = Set<UInt16>()
    @Published private(set) var typing = false
    @Published private(set) var lockMessage: String?
    private(set) var typesText = false
    private let backend: ViewerBackend
    private let work = DispatchQueue(label: "dev.streetlight.ios.trackpad", qos: .userInitiated)
    private var current: ViewerAttempt?
    private var watch: Task<Void, Never>?

    init(host: SavedViewerHost, backend: ViewerBackend = .live) {
        self.host = host
        self.backend = backend
    }

    func open() {
        close()
        state = .connecting
        let attempt = ViewerAttempt(route: host.address, expected: host.fingerprint)
        current = attempt
        let name = ViewerModel.clientName(UIDevice.current.userInterfaceIdiom == .pad ? "Streetlight iPad" : "Streetlight iPhone")
        let title = host.title
        work.async { [backend, weak self] in
            guard !attempt.isCancelled else { return }
            let result = Result {
                let (peer, welcome) = try backend.connect(attempt.route, attempt.expected, name)
                guard attempt.install(peer) else { return }
                guard welcome.paired else { throw CoreError("\(title) no longer knows this device. Connect to it to pair again.") }
                guard welcome.capabilities?.inputOnly == true else { throw CoreError("\(title) can’t be used this way.") }
                try peer.startTrackpad()
                guard peer.armInput() else { throw CoreError("\(title) gave this device no control.") }
            }
            DispatchQueue.main.async {
                guard let self, self.current === attempt else { return }
                switch result {
                case .success:
                    self.typesText = attempt.peer?.supportsText == true
                    self.state = .live
                    self.observe(attempt)
                case let .failure(error): self.end(error.localizedDescription)
                }
            }
        }
    }

    private func observe(_ attempt: ViewerAttempt) {
        watch = Task { [weak self] in
            while !Task.isCancelled {
                do { try await Task.sleep(for: .milliseconds(500)) } catch { return }
                guard let self, self.current === attempt else { return }
                if let reason = attempt.peer?.stopReason { return self.end(reason) }
                let lock = attempt.peer?.lockMessage
                if lock != self.lockMessage { self.lockMessage = lock }
            }
        }
    }

    /// Ctrl+Option+Shift+Z (UX-5); the page offers to connect again.
    func release() { if state == .live { end("Control was released with the keyboard.") } }

    private func end(_ reason: String) {
        close()
        state = .ended(reason)
    }

    /// Lets go of everything; `open` connects again.
    func close() {
        watch?.cancel()
        watch = nil
        held.removeAll()
        typing = false
        lockMessage = nil
        if state == .live { state = .connecting }
        guard let attempt = current else { return }
        current = nil
        attempt.peer?.pauseInput()
        attempt.invalidate(interrupt: true)
        work.async { attempt.drain() }
    }

    func send(_ event: ViewerInputEvent) {
        if state == .live { current?.peer?.sendInput(event) }
    }

    func key(_ code: UInt16, down: Bool) {
        guard state == .live else { return }
        let changed = down ? held.insert(code).inserted : held.remove(code) != nil
        if changed { send(.key(code, down)) }
    }

    func shortcut(_ code: UInt16) {
        guard !held.contains(code) else { return }
        key(code, down: true)
        key(code, down: false)
    }

    func setTyping(_ on: Bool) { typing = on && state == .live && typesText }

    func type(_ new: String, replacing old: String) {
        if !held.isEmpty, new.hasPrefix(old), new.count == old.count + 1,
           let code = new.last.flatMap(evdevCode(for:)) { return shortcut(code) }
        send(.text(old, new))
    }
}

/// What fingers on the trackpad mean: one moves and taps, two scroll and right-click, a held one drags.
struct TrackpadGesture {
    static let holdTime = 0.5
    private static let slop = 8.0
    private var fingers = 0
    private var moved = false
    private var dragging = false
    private var origin = CGPoint.zero
    private var last = CGPoint.zero
    private var lastTime = 0.0
    private var startedAt = 0.0
    private var rest = CGPoint.zero

    /// How far the pointer goes for each point of a finger at `speed` points a second: slowly for
    /// aiming, further for a flick
    static func gain(_ speed: Double) -> Double { 1 + 2 * min(max((speed - 150) / 1200, 0), 1) }

    /// `count` fingers are down now, one of them new.
    mutating func began(count: Int, at point: CGPoint, time: Double) {
        if count == 1 {
            self = Self()
            startedAt = time
        }
        fingers = max(fingers, count)
        (origin, last, lastTime) = (point, point, time)
    }

    /// A finger lifted and others stay: their middle is elsewhere, which moves nothing.
    mutating func lifted(rest point: CGPoint) { (origin, last) = (point, point) }

    mutating func moved(to point: CGPoint, time: Double) -> ViewerInputEvent? {
        defer { (last, lastTime) = (point, time) }
        if !moved && !dragging {
            guard hypot(point.x - origin.x, point.y - origin.y) > Self.slop else { return nil }
            moved = true
        }
        let (dx, dy) = (point.x - last.x, point.y - last.y)
        let scrolls = fingers >= 2 && !dragging
        let scale = scrolls ? 6 : 1.5 * Self.gain(hypot(dx, dy) / max(time - lastTime, 0.001))
        rest.x += dx * scale
        rest.y += dy * scale
        let (x, y) = (Int32(clamping: Int(rest.x)), Int32(clamping: Int(rest.y)))
        guard x != 0 || y != 0 else { return nil }
        rest.x -= Double(x)
        rest.y -= Double(y)
        guard scrolls else { return .move(x, y) }
        return abs(x) > abs(y) ? .scroll(-x, 0) : .scroll(0, y)
    }

    /// `holdTime` passed since the first finger came down.
    mutating func held() -> ViewerInputEvent? {
        guard fingers == 1, !moved, !dragging else { return nil }
        dragging = true
        return .button(0, true)
    }

    /// The last finger lifted.
    mutating func ended(time: Double, cancelled: Bool = false) -> [ViewerInputEvent] {
        defer { self = Self() }
        if dragging { return [.button(0, false)] }
        guard !cancelled, !moved, time - startedAt < Self.holdTime, (1...3).contains(fingers) else { return [] }
        let button = UInt8(fingers - 1)
        return [.button(button, true), .button(button, false)]
    }
}

final class TrackpadSurface: UIView {
    private let model: TrackpadModel
    private let keyboard = RemoteKeyboard()
    private var gesture = TrackpadGesture()
    private var hold: DispatchWorkItem?
    private var down = Set<UITouch>()

    init(model: TrackpadModel) {
        self.model = model
        super.init(frame: .zero)
        isMultipleTouchEnabled = true
        isAccessibilityElement = true
        accessibilityLabel = "Trackpad"
        accessibilityIdentifier = "trackpad"
        accessibilityTraits = .allowsDirectInteraction
        addSubview(keyboard)
        keyboard.pressed = { [weak self] presses, down in self?.handle(presses, down: down) ?? presses }
        keyboard.typed = { [weak self] old, new in self?.model.type(new, replacing: old) }
        keyboard.closed = { [weak self] in self?.model.setTyping(false) }
    }

    required init?(coder: NSCoder) { return nil }

    override var canBecomeFirstResponder: Bool { true }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil { becomeFirstResponder() } else { hold?.cancel() }
    }

    func show(typing: Bool) {
        guard typing != keyboard.isFirstResponder else { return }
        if typing { keyboard.becomeFirstResponder() } else { becomeFirstResponder() }
    }

    private var middle: CGPoint {
        let points = down.map { $0.location(in: self) }
        let count = CGFloat(max(points.count, 1))
        return CGPoint(x: points.reduce(0) { $0 + $1.x } / count, y: points.reduce(0) { $0 + $1.y } / count)
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        let first = down.isEmpty
        down.formUnion(touches)
        let time = touches.first?.timestamp ?? 0
        if first { gesture.began(count: 1, at: middle, time: time) }
        hold?.cancel()
        if down.count > 1 { return gesture.began(count: down.count, at: middle, time: time) }
        let hold = DispatchWorkItem { [weak self] in
            guard let self, let event = self.gesture.held() else { return }
            self.model.send(event)
            UIImpactFeedbackGenerator(style: .medium).impactOccurred()
        }
        self.hold = hold
        DispatchQueue.main.asyncAfter(deadline: .now() + TrackpadGesture.holdTime, execute: hold)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        if let event = gesture.moved(to: middle, time: touches.first?.timestamp ?? 0) { model.send(event) }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) { lift(touches, cancelled: false) }
    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) { lift(touches, cancelled: true) }

    private func lift(_ touches: Set<UITouch>, cancelled: Bool) {
        down.subtract(touches)
        guard down.isEmpty else { return gesture.lifted(rest: middle) }
        hold?.cancel()
        gesture.ended(time: touches.first?.timestamp ?? 0, cancelled: cancelled).forEach(model.send)
    }

    private func handle(_ presses: Set<UIPress>, down: Bool) -> Set<UIPress> {
        presses.filter { press in
            guard let key = press.key, let code = evdevCode(for: key) else { return true }
            if down, key.releasesControl { model.release(); return false }
            model.key(code, down: down)
            return false
        }
    }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        let remaining = handle(presses, down: true)
        if !remaining.isEmpty { super.pressesBegan(remaining, with: event) }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        let remaining = handle(presses, down: false)
        if !remaining.isEmpty { super.pressesEnded(remaining, with: event) }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        pressesEnded(presses, with: event)
    }
}

private struct TrackpadArea: UIViewRepresentable {
    @ObservedObject var model: TrackpadModel
    func makeUIView(context: Context) -> TrackpadSurface { TrackpadSurface(model: model) }
    func updateUIView(_ view: TrackpadSurface, context: Context) {
        let typing = model.typing
        // Changing the first responder publishes, which SwiftUI doesn't allow during an update.
        DispatchQueue.main.async { view.show(typing: typing) }
    }
}

struct TrackpadScreen: View {
    @StateObject private var model: TrackpadModel
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase

    init(host: SavedViewerHost) { _model = StateObject(wrappedValue: TrackpadModel(host: host)) }

    private static let keys: [(String, String, UInt16)] = [
        ("Esc", "Escape", 1), ("Tab", "Tab", 15), ("←", "Left arrow", 105), ("↑", "Up arrow", 103), ("↓", "Down arrow", 108),
        ("→", "Right arrow", 106), ("Enter", "Enter", 28), ("⏯", "Play or pause", 164), ("Vol −", "Volume down", 114),
        ("Vol +", "Volume up", 115), ("Mute", "Mute", 113)]

    var body: some View {
        NavigationStack {
            VStack(spacing: 12) {
                switch model.state {
                case .connecting:
                    ProgressView("Connecting to \(model.host.title)").frame(maxHeight: .infinity)
                case let .ended(reason):
                    ContentUnavailableView {
                        Label("Not connected", systemImage: "rectangle.and.hand.point.up.left")
                    } description: { Text(reason) } actions: {
                        Button("Try again") { model.open() }.buttonStyle(.borderedProminent)
                    }
                case .live:
                    toolbar
                    if let message = model.lockMessage { Label(message, systemImage: "lock.fill").font(.subheadline) }
                    TrackpadArea(model: model)
                        .background(Color(uiColor: .secondarySystemBackground), in: RoundedRectangle(cornerRadius: 20))
                    Text("Tap to click, with two fingers to right-click. Slide two fingers to scroll, and hold to drag.")
                        .font(.footnote).foregroundStyle(.secondary).multilineTextAlignment(.center)
                }
            }
            .padding(12)
            .navigationTitle(model.host.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .preferredColorScheme(.dark)
        .onChange(of: scenePhase, initial: true) { _, phase in
            if phase == .background { model.close() }
            else if phase == .active, model.state == .connecting { model.open() }
        }
        .onDisappear { model.close() }
    }

    private var toolbar: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                if model.typesText {
                    Button(model.typing ? "Hide keyboard" : "Keyboard",
                           systemImage: model.typing ? "keyboard.chevron.compact.down" : "keyboard") { model.setTyping(!model.typing) }
                        .labelStyle(.iconOnly)
                        .frame(minWidth: 44, minHeight: 44)
                }
                ForEach(Self.keys, id: \.2) { title, spoken, code in
                    Button(title) { model.shortcut(code) }.accessibilityLabel(spoken).frame(minWidth: 44, minHeight: 44)
                }
                ForEach([("Ctrl", UInt16(29)), ("Shift", 42), ("Alt", 56), ("⌘", 125)], id: \.1) { title, code in
                    let pressed = model.held.contains(code)
                    Button(title) { model.key(code, down: !pressed) }
                        .accessibilityValue(pressed ? "Pressed" : "Released")
                        .frame(minWidth: 44, minHeight: 44)
                        .background(pressed ? Color.orange.opacity(0.2) : .clear, in: RoundedRectangle(cornerRadius: 8))
                }
            }
            .buttonStyle(.bordered)
        }
    }
}
