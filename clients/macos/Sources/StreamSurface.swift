import AppKit
import AVFoundation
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

/// The host's pointer now, for a stream this Mac draws it on (`cursor_metadata`).
struct HostPointer: Equatable {
    /// In the source picture's pixels, top-left origin
    var x, y: Int32
    var source: CGSize
    var shapeID: UInt32
    var visible: Bool
    /// A game on the host took the mouse: lock this Mac's pointer and send relative motion.
    var captured: Bool
}

/// A pointer image from the host, in its premultiplied RGBA pixels.
struct PointerImage {
    let id: UInt32
    let image: CGImage
    let size: CGSize
    /// From the image's top left, in pixels
    let hotspot: CGPoint

    init?(id: UInt32, rgba: Data, width: Int, height: Int, hotspot: CGPoint) {
        guard width > 0, height > 0, rgba.count == width * height * 4, let provider = CGDataProvider(data: rgba as CFData),
              let space = CGColorSpace(name: CGColorSpace.sRGB),
              let image = CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4,
                                  space: space, bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
                                  provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent) else { return nil }
        (self.id, self.image, self.size, self.hotspot) = (id, image, CGSize(width: width, height: height), hotspot)
    }
}

protocol PointerSource: AnyObject {
    func pointer() -> HostPointer?
    func pointerImage(_ id: UInt32) -> PointerImage?
}

/// Takes this Mac's own pointer for a game, and gives it back. The checks use a stand-in.
protocol LocalPointerLock {
    func lock()
    /// `at`: where to leave the pointer, in global display coordinates (top-left origin)
    func unlock(at: CGPoint?)
}

struct SystemPointerLock: LocalPointerLock {
    func lock() {
        _ = CGAssociateMouseAndMouseCursorPosition(0)
        NSCursor.hide()
    }

    func unlock(at point: CGPoint?) {
        if let point { _ = CGWarpMouseCursorPosition(point) }
        _ = CGAssociateMouseAndMouseCursorPosition(1)
        NSCursor.unhide()
    }
}

struct VideoSurface: NSViewRepresentable {
    let input: RemoteInput
    let media: DesktopMedia
    let info: StreamInfo
    let control: Bool
    let actualPixels: Bool
    var pointer: PointerSource? = nil
    var relativeAllowed = true
    /// How frames show (GAME-8)
    var pacing = FramePacing.latency
    /// The view's size in pixels whenever it changes
    var onSize: ((Int, Int) -> Void)? = nil
    /// Files dropped on the stream: whether they were taken (DESK-4). Nil takes no drops.
    var onDrop: (([URL]) -> Bool)? = nil
    /// One screen's part of a stream of all this Mac's screens, and that screen (DESK-7)
    var tile: (ScreenTile, NSScreen)? = nil
    let onFocus: (Bool) -> Void

    func makeNSView(context: Context) -> StreamNSView { StreamNSView(input: input) }

    func updateNSView(_ view: StreamNSView, context: Context) {
        view.onFocus = onFocus
        view.onSize = onSize
        view.onDrop = onDrop
        view.setVideo(media, width: info.width, height: info.height)
        view.pacing = (pacing, info.fps)
        view.control = control
        view.actualPixels = actualPixels
        view.pointerSource = pointer
        view.relativeAllowed = relativeAllowed
        view.tile = tile?.0
        view.fillScreen = tile?.1
    }

    static func dismantleNSView(_ view: StreamNSView, coordinator: ()) {
        view.disarm()
        view.fillScreen = nil
    }
}

final class StreamNSView: NSView {
    private let input: RemoteInput
    private weak var media: DesktopMedia?
    /// The layer showing the stream: the media's own, or one of its others (DESK-7)
    private weak var video: AVSampleBufferDisplayLayer?
    /// The part of the frame this view shows, filling it: one of this Mac's screens (DESK-7)
    var tile: ScreenTile? { didSet { if oldValue != tile { disarm(); needsLayout = true } } }
    /// The screen this view's window fills while it shows a tile
    var fillScreen: NSScreen? { didSet { if fillScreen !== oldValue { DispatchQueue.main.async { [weak self] in self?.fill() } } } }
    private var filled = false
    private var width = 0, height = 0
    private var lastMotion = -Double.infinity
    private var wheel = DesktopScroll()
    private var mouseMonitor: Any?
    private var escapeMonitor: Any?
    private var pan = CGPoint.zero
    var actualPixels = false { didSet { if oldValue != actualPixels { disarm(); pan = .zero; needsLayout = true } } }
    private var observers: [NSObjectProtocol] = []
    var onFocus: ((Bool) -> Void)?
    var onSize: ((Int, Int) -> Void)?
    var onDrop: (([URL]) -> Bool)?
    private var reportedSize: (Int, Int)?
    var control = false { didSet { if oldValue && !control { disarm() }; pointerRectsChanged() } }

    /// The host's pointer, for a stream this Mac draws it on; nil when the video has it.
    weak var pointerSource: PointerSource? {
        didSet { if pointerSource !== oldValue { pointerImage = nil; followPointer(); pointerRectsChanged() } }
    }
    /// Whether the host takes relative motion: not when the stream shows all its monitors.
    var relativeAllowed = true
    private let pointerLayer = CALayer()
    private var pointerImage: PointerImage?
    /// Where this Mac's pointer is over the picture while it controls the host, to draw the
    /// host's pointer there without waiting for the host
    private var localPoint: CGPoint?
    /// A game on the host has this Mac's pointer (GAME-7).
    private(set) var capturing = false
    private var remainder = CGPoint.zero
    private var pointerTimer: Timer?
    private let lock: LocalPointerLock
    private static let blankCursor = NSCursor(image: NSImage(size: NSSize(width: 1, height: 1)), hotSpot: .zero)

    init(input: RemoteInput, lock: LocalPointerLock = SystemPointerLock()) {
        self.input = input
        self.lock = lock
        super.init(frame: .zero)
        registerForDraggedTypes([.fileURL])
        wantsLayer = true
        layer?.backgroundColor = NSColor.black.cgColor
        layer?.masksToBounds = true
        pointerLayer.isHidden = true
        pointerLayer.zPosition = 1
        pointerLayer.contentsGravity = .resize
        pointerLayer.actions = ["position": NSNull(), "bounds": NSNull(), "contents": NSNull(), "hidden": NSNull()]
        setAccessibilityLabel("Remote desktop")
    }

    required init?(coder: NSCoder) { nil }

    override var acceptsFirstResponder: Bool { control }
    override func becomeFirstResponder() -> Bool {
        guard acceptsFirstResponder else { return false }
        reportFocus(true)
        pointerRectsChanged()
        return true
    }

    override func resignFirstResponder() -> Bool {
        releaseCapture(at: nil)
        localPoint = nil
        input.release()
        wheel = DesktopScroll()
        reportFocus(false)
        pointerRectsChanged()
        return true
    }

    private func reportFocus(_ value: Bool) {
        // SwiftUI can call us during view updates. Update its label in the next turn.
        DispatchQueue.main.async { [weak self] in self?.onFocus?(value) }
    }

    func disarm() {
        releaseCapture(at: nil)
        localPoint = nil
        input.release()
        if let window, window.firstResponder === self { window.makeFirstResponder(nil) }
    }

    deinit { removeMonitoring() }

    private func removeMonitoring() {
        pointerTimer?.invalidate()
        pointerTimer = nil
        releaseCapture(at: nil)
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

    private let refresh = RefreshRate()
    /// How frames show, and the stream's rate: a variable-refresh screen is asked for one that suits
    /// them (GAME-8).
    var pacing: (FramePacing, Int)? { didSet { if oldValue.map({ $0.0 != pacing?.0 || $0.1 != pacing?.1 }) ?? true { askForRate() } } }

    private func askForRate() {
        guard let (pacing, fps) = pacing, let screen = window?.screen else { return refresh.stop() }
        refresh.ask(for: pacing.refreshRate(fps: fps, highest: screen.maximumFramesPerSecond)) { displayLink(target: $0, selector: $1) }
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        askForRate()
        guard let window else { return }
        if fillScreen != nil { DispatchQueue.main.async { [weak self] in self?.fill() } }
        window.acceptsMouseMovedEvents = true
        let timer = Timer(timeInterval: 1.0 / 240, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.followPointer() }
        }
        RunLoop.main.add(timer, forMode: .common)
        pointerTimer = timer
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

    /// Shows `media` in its own layer, or in `output`, another it feeds.
    func setVideo(_ media: DesktopMedia, width: Int, height: Int, output: AVSampleBufferDisplayLayer? = nil) {
        if self.media !== media || (output != nil && video !== output) {
            let shown = output ?? media.layer
            layer?.sublayers?.forEach { $0.removeFromSuperlayer() }
            layer?.addSublayer(shown)
            layer?.addSublayer(pointerLayer)
            self.media = media
            video = shown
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
        if let rect = picture { video?.frame = rect }
        video?.videoGravity = .resize
        CATransaction.commit()
        pointerRectsChanged()
        followPointer()
        let size = VideoGeometry.pixels(of: bounds.size, scale: window?.backingScaleFactor ?? 1)
        if reportedSize.map({ $0 != size }) ?? true {
            reportedSize = size
            // After this layout pass, not inside a SwiftUI update.
            DispatchQueue.main.async { [weak self] in self?.onSize?(size.0, size.1) }
        }
    }

    /// While this Mac controls the host, the host's pointer drawn here stands in for its own.
    override func resetCursorRects() {
        if pointerSource != nil, takingInput, let visible { addCursorRect(visible, cursor: Self.blankCursor) }
    }

    /// Fills `fillScreen` with this view's window, full screen, and leaves full screen once it has none.
    private func fill() {
        guard let window else { return }
        let full = window.styleMask.contains(.fullScreen)
        if let screen = fillScreen {
            guard !full else { return }
            window.setFrame(screen.visibleFrame, display: true)
            window.toggleFullScreen(nil)
            filled = true
        } else if filled {
            filled = false
            if full { window.toggleFullScreen(nil) }
        }
    }

    private func pointerRectsChanged() { window?.invalidateCursorRects(for: self) }

    /// Where the host's pointer is drawn, if it is
    var drawnPointer: CGRect? { pointerLayer.isHidden ? nil : pointerLayer.frame }

    /// Draws the host's pointer, and takes this Mac's pointer while a game on the host has hidden
    /// its own (GAME-7). Runs on every display refresh.
    func followPointer() {
        guard let source = pointerSource, let p = source.pointer(), let picture else {
            pointerLayer.isHidden = true
            releaseCapture(at: nil)
            return
        }
        if p.shapeID != 0, p.shapeID != pointerImage?.id, let image = source.pointerImage(p.shapeID) {
            pointerImage = image
            pointerLayer.contents = image.image
        }
        let hostPoint = p.x >= 0 && p.y >= 0 ? VideoGeometry.viewPoint(x: p.x, y: p.y, source: p.source, in: picture) : nil
        if p.captured, !capturing, relativeAllowed, takingInput, localPoint != nil {
            lock.lock()
            (capturing, remainder) = (true, .zero)
        } else if capturing, !p.captured || !takingInput {
            releaseCapture(at: p.captured ? nil : hostPoint)
        }
        guard p.visible, !capturing, let image = pointerImage, image.id == p.shapeID,
              let at = (takingInput ? localPoint : nil) ?? hostPoint, visible?.contains(at) == true else {
            pointerLayer.isHidden = true
            return
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        pointerLayer.frame = VideoGeometry.pointerFrame(at: at, image: image.size, hotspot: image.hotspot, source: p.source, in: picture)
        pointerLayer.isHidden = false
        CATransaction.commit()
    }

    /// Gives this Mac its pointer back, at `viewPoint` when the host's pointer showed up again there.
    private func releaseCapture(at viewPoint: CGPoint?) {
        guard capturing else { return }
        capturing = false
        let screen = viewPoint.flatMap { point in window.map { $0.convertPoint(toScreen: convert(point, to: nil)) } }
        let primaryTop = NSScreen.screens.first?.frame.maxY ?? 0
        lock.unlock(at: screen.map { CGPoint(x: $0.x, y: primaryTop - $0.y) })
        if let viewPoint { localPoint = viewPoint }
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        needsLayout = true
    }

    private var picture: CGRect? {
        if let tile { return VideoGeometry.tiled(in: bounds, width: width, height: height, tile: tile)?.picture }
        if actualPixels, let actual = VideoGeometry.actual(in: bounds, width: width, height: height,
                backingScale: window?.backingScaleFactor ?? 1, pan: pan) {
            pan = actual.pan
            return actual.rect
        }
        return VideoGeometry.picture(in: bounds, width: width, height: height)
    }

    /// Where the picture shows: its tile, or all of it
    private var visible: CGRect? {
        if let tile { return VideoGeometry.tiled(in: bounds, width: width, height: height, tile: tile)?.visible }
        return picture
    }

    private var takingInput: Bool { control && window?.isKeyWindow == true && window?.firstResponder === self }

    private func position(_ event: NSEvent, clamp: Bool = false) -> (UInt16, UInt16)? {
        guard let picture, let visible else { return nil }
        let point = convert(event.locationInWindow, from: nil)
        // Over another screen's tile only while dragging there.
        guard clamp || visible.contains(point) else { return nil }
        return VideoGeometry.pointer(point, in: picture, clamp: clamp)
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
        if !capturing {
            localPoint = convert(event.locationInWindow, from: nil)
            input.peer?.point(x, y)
        }
        input.button(UInt8(event.buttonNumber), true)
    }

    private func lift(_ event: NSEvent) {
        guard takingInput, (0...4).contains(event.buttonNumber), input.buttons.contains(UInt8(event.buttonNumber)) else { return }
        if !capturing, let (x, y) = position(event, clamp: true) { input.peer?.point(x, y) }
        input.button(UInt8(event.buttonNumber), false)
    }

    private func move(_ event: NSEvent, dragging: Bool = false) {
        guard takingInput else { return }
        if capturing {
            // The pointer stays put while a game has it; only the motion goes to the host.
            remainder.x += event.deltaX
            remainder.y += event.deltaY
            let (dx, dy) = (remainder.x.rounded(.towardZero), remainder.y.rounded(.towardZero))
            remainder.x -= dx
            remainder.y -= dy
            if dx != 0 || dy != 0 { input.peer?.moveBy(Int32(dx), Int32(dy)) }
            return
        }
        let inside = position(event) != nil
        localPoint = inside ? convert(event.locationInWindow, from: nil) : nil
        guard event.timestamp - lastMotion >= 1.0 / 120,
              let (x, y) = position(event, clamp: dragging && !input.buttons.isEmpty) else { return }
        lastMotion = event.timestamp
        input.peer?.point(x, y)
    }

    override func scrollWheel(with event: NSEvent) {
        if actualPixels && tile == nil && (!takingInput || event.modifierFlags.contains(.option)) {
            pan.x += event.scrollingDeltaX
            pan.y -= event.scrollingDeltaY
            needsLayout = true
            return
        }
        guard takingInput, let (px, py) = position(event) else { return }
        if !capturing { input.peer?.point(px, py) }
        let (x, y) = wheel.add(x: event.scrollingDeltaX, y: event.scrollingDeltaY, precise: event.hasPreciseScrollingDeltas)
        if x != 0 || y != 0 { input.peer?.scroll(x, y) }
    }
}

/// Files dragged from Finder onto the stream go to the host (DESK-4).
extension StreamNSView {
    private func droppedURLs(_ info: NSDraggingInfo) -> [URL] {
        info.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        onDrop != nil && !droppedURLs(sender).isEmpty ? .copy : []
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        let urls = droppedURLs(sender)
        return !urls.isEmpty && onDrop?(urls) == true
    }
}
