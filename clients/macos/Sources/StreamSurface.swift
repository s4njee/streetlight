import AppKit
import SwiftUI

final class RemoteInput {
    weak var peer: InputPeer? {
        didSet { if oldValue !== peer { release(using: oldValue) } }
    }
    var keys: Set<UInt16> = []
    var buttons: Set<UInt8> = []

    func key(_ code: UInt16, _ down: Bool) {
        guard let peer else { return }
        let changed = down ? keys.insert(code).inserted : keys.remove(code) != nil
        if changed { peer.key(code, down) }
    }

    func button(_ number: UInt8, _ down: Bool) {
        guard let peer else { return }
        let changed = down ? buttons.insert(number).inserted : buttons.remove(number) != nil
        if changed { peer.button(number, down) }
    }

    func release() { release(using: peer) }

    private func release(using target: InputPeer?) {
        for button in buttons.sorted() { target?.button(button, false) }
        for key in keys.sorted() { target?.key(key, false) }
        buttons.removeAll()
        keys.removeAll()
    }
}

struct VideoSurface: NSViewRepresentable {
    let input: RemoteInput
    let media: DesktopMedia
    let info: StreamInfo
    let control: Bool
    let actualPixels: Bool
    let onFocus: (Bool) -> Void

    func makeNSView(context: Context) -> StreamNSView { StreamNSView(input: input) }

    func updateNSView(_ view: StreamNSView, context: Context) {
        view.onFocus = onFocus
        view.setVideo(media, width: info.width, height: info.height)
        view.control = control
        view.actualPixels = actualPixels
    }

    static func dismantleNSView(_ view: StreamNSView, coordinator: ()) { view.disarm() }
}

final class StreamNSView: NSView {
    private let input: RemoteInput
    private weak var media: DesktopMedia?
    private var width = 0, height = 0
    private var lastMotion = -Double.infinity
    private var wheel = DesktopScroll()
    private var mouseMonitor: Any?
    private var escapeMonitor: Any?
    private var pan = CGPoint.zero
    var actualPixels = false { didSet { if oldValue != actualPixels { disarm(); pan = .zero; needsLayout = true } } }
    private var observers: [NSObjectProtocol] = []
    var onFocus: ((Bool) -> Void)?
    var control = false { didSet { if oldValue && !control { disarm() } } }

    init(input: RemoteInput) {
        self.input = input
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = NSColor.black.cgColor
        layer?.masksToBounds = true
        setAccessibilityLabel("Remote desktop")
    }

    required init?(coder: NSCoder) { nil }

    override var acceptsFirstResponder: Bool { control }
    override func becomeFirstResponder() -> Bool {
        guard acceptsFirstResponder else { return false }
        reportFocus(true)
        return true
    }

    override func resignFirstResponder() -> Bool {
        input.release()
        wheel = DesktopScroll()
        reportFocus(false)
        return true
    }

    private func reportFocus(_ value: Bool) {
        // SwiftUI can call us during view updates. Update its label in the next turn.
        DispatchQueue.main.async { [weak self] in self?.onFocus?(value) }
    }

    func disarm() {
        input.release()
        if let window, window.firstResponder === self { window.makeFirstResponder(nil) }
    }

    deinit { removeMonitoring() }

    private func removeMonitoring() {
        if let mouseMonitor { NSEvent.removeMonitor(mouseMonitor) }
        mouseMonitor = nil
        if let escapeMonitor { NSEvent.removeMonitor(escapeMonitor) }
        escapeMonitor = nil
        for observer in observers { NotificationCenter.default.removeObserver(observer) }
        observers.removeAll()
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        removeMonitoring()
        disarm()
        super.viewWillMove(toWindow: newWindow)
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        guard let window else { return }
        window.acceptsMouseMovedEvents = true
        let center = NotificationCenter.default
        for (name, object) in [(NSWindow.didResignKeyNotification, window as AnyObject?),
                               (NSMenu.didBeginTrackingNotification, nil),
                               (NSApplication.didResignActiveNotification, nil)] {
            observers.append(center.addObserver(forName: name, object: object, queue: .main) { [weak self] _ in
                self?.disarm()
            })
        }
        escapeMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self, let window = self.window, event.window === window, event.keyCode == 53,
                  window.styleMask.contains(.fullScreen) else { return event }
            self.disarm()
            window.toggleFullScreen(nil)
            return nil
        }
        mouseMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown]) { [weak self] event in
            if let self, self.window?.firstResponder === self,
               (event.window !== self.window || self.position(event) == nil) { self.disarm() }
            return event
        }
    }

    func setVideo(_ media: DesktopMedia, width: Int, height: Int) {
        if self.media !== media {
            layer?.sublayers?.forEach { $0.removeFromSuperlayer() }
            layer?.addSublayer(media.layer)
            self.media = media
            pan = .zero
        }
        self.width = width
        self.height = height
        needsLayout = true
    }

    override func layout() {
        super.layout()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        if let rect = picture { media?.layer.frame = rect }
        media?.layer.videoGravity = .resize
        CATransaction.commit()
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        needsLayout = true
    }

    private var picture: CGRect? {
        if actualPixels, let actual = VideoGeometry.actual(in: bounds, width: width, height: height,
                backingScale: window?.backingScaleFactor ?? 1, pan: pan) {
            pan = actual.pan
            return actual.rect
        }
        return VideoGeometry.picture(in: bounds, width: width, height: height)
    }

    private var takingInput: Bool { control && window?.isKeyWindow == true && window?.firstResponder === self }

    private func position(_ event: NSEvent, clamp: Bool = false) -> (UInt16, UInt16)? {
        guard let picture else { return nil }
        return VideoGeometry.pointer(convert(event.locationInWindow, from: nil), in: picture, clamp: clamp)
    }

    override func keyDown(with event: NSEvent) {
        guard takingInput else { super.keyDown(with: event); return }
        if event.keyCode == 53 { disarm(); return } // Escape is always local while controlling.
        guard !event.isARepeat, let code = DesktopKeys.evdev[event.keyCode] else { return }
        input.key(code, true)
    }

    override func keyUp(with event: NSEvent) {
        if takingInput, let code = DesktopKeys.evdev[event.keyCode] { input.key(code, false) }
    }

    override func flagsChanged(with event: NSEvent) {
        guard takingInput, let code = DesktopKeys.evdev[event.keyCode] else { return }
        if event.keyCode == 57 { input.key(code, true); input.key(code, false) }
        if let mask = DesktopKeys.modifierMask[event.keyCode] {
            input.key(code, (event.modifierFlags.rawValue & mask) != 0)
        }
    }

    override func mouseDown(with event: NSEvent) { press(event) }
    override func rightMouseDown(with event: NSEvent) { press(event) }
    override func otherMouseDown(with event: NSEvent) { press(event) }
    override func mouseUp(with event: NSEvent) { lift(event) }
    override func rightMouseUp(with event: NSEvent) { lift(event) }
    override func otherMouseUp(with event: NSEvent) { lift(event) }
    override func mouseMoved(with event: NSEvent) { move(event) }
    override func mouseDragged(with event: NSEvent) { move(event, dragging: true) }
    override func rightMouseDragged(with event: NSEvent) { move(event, dragging: true) }
    override func otherMouseDragged(with event: NSEvent) { move(event, dragging: true) }

    private func press(_ event: NSEvent) {
        guard control, window?.isKeyWindow == true, let (x, y) = position(event), (0...4).contains(event.buttonNumber) else { return }
        guard window?.makeFirstResponder(self) == true else { return }
        input.peer?.point(x, y)
        input.button(UInt8(event.buttonNumber), true)
    }

    private func lift(_ event: NSEvent) {
        guard takingInput, (0...4).contains(event.buttonNumber), input.buttons.contains(UInt8(event.buttonNumber)) else { return }
        if let (x, y) = position(event, clamp: true) { input.peer?.point(x, y) }
        input.button(UInt8(event.buttonNumber), false)
    }

    private func move(_ event: NSEvent, dragging: Bool = false) {
        guard takingInput, event.timestamp - lastMotion >= 1.0 / 120,
              let (x, y) = position(event, clamp: dragging && !input.buttons.isEmpty) else { return }
        lastMotion = event.timestamp
        input.peer?.point(x, y)
    }

    override func scrollWheel(with event: NSEvent) {
        if actualPixels && (!takingInput || event.modifierFlags.contains(.option)) {
            pan.x += event.scrollingDeltaX
            pan.y -= event.scrollingDeltaY
            needsLayout = true
            return
        }
        guard takingInput, let (px, py) = position(event) else { return }
        input.peer?.point(px, py)
        let (x, y) = wheel.add(x: event.scrollingDeltaX, y: event.scrollingDeltaY, precise: event.hasPreciseScrollingDeltas)
        if x != 0 || y != 0 { input.peer?.scroll(x, y) }
    }
}
