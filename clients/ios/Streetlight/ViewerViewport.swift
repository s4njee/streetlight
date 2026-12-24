import SwiftUI
import UIKit

enum ViewerViewportGeometry {
    static func fit(_ pixels: CGSize, in bounds: CGSize) -> CGRect {
        guard pixels.width > 0, pixels.height > 0, bounds.width > 0, bounds.height > 0 else { return .zero }
        let scale = min(bounds.width / pixels.width, bounds.height / pixels.height)
        let size = CGSize(width: pixels.width * scale, height: pixels.height * scale)
        return CGRect(x: (bounds.width - size.width) / 2, y: (bounds.height - size.height) / 2,
                      width: size.width, height: size.height)
    }

    static func actualPixelZoom(pixels: CGSize, fitted: CGSize, screenScale: CGFloat) -> CGFloat {
        guard fitted.width > 0, screenScale > 0 else { return 1 }
        return pixels.width / (fitted.width * screenScale)
    }
}

struct ViewerZoomRequest: Equatable {
    enum Mode { case fit, pixels }
    let id = UUID()
    let mode: Mode
}

struct ViewerSurface: UIViewRepresentable {
    let media: ViewerMedia
    let format: ViewerFormat?
    let zoom: ViewerZoomRequest
    @ObservedObject var model: ViewerModel

    func makeUIView(context: Context) -> ViewerViewport { ViewerViewport(video: media.view) }
    func updateUIView(_ viewport: ViewerViewport, context: Context) {
        viewport.setPicture(pixels: CGSize(width: format?.width ?? 1280, height: format?.height ?? 720), zoom: zoom)
        viewport.setControl(model)
        viewport.onPixels = { [weak model] pixels in model?.viewResized(pixels) }
    }
}

/// Changes the local viewport without altering the host's mode. The media
/// layer stays attached to the same UIKit surface through zoom and rotation.
final class ViewerViewport: UIScrollView, UIScrollViewDelegate, UIGestureRecognizerDelegate, UIPointerInteractionDelegate {
    private let canvas = UIView()
    private let video: VideoView
    private let touchscreen = ViewerTouchSurface()
    private var pixels = CGSize(width: 1280, height: 720)
    private var zoom = ViewerZoomRequest(mode: .fit)
    private var applied: UUID?
    private var laidOutBounds = CGSize.zero
    private var laidOutPixels = CGSize.zero
    private var laidOutScale: CGFloat = 0
    private var actualZoom: CGFloat = 1
    private weak var input: ViewerModel?
    private var forwarding = false
    private var directTouch = false
    private let keyboard = RemoteKeyboard()
    private var handingOver = false
    private var cursor = CGPoint(x: 0.5, y: 0.5)
    /// The host's pointer, drawn here so it moves without waiting for the picture (GAME-7)
    private let pointerLayer = CALayer()
    private var pointerImage: PointerImage?
    private var everyRefresh: CADisplayLink?
    private let mouse: MouseLocking
    /// A game on the host took the mouse: motion goes there as steps, without a place.
    private(set) var taken = false
    /// The host's pointer was put at `cursor` since control began.
    private var placed = false
    private var steps = CGPoint.zero
    private var wheelSteps = CGPoint.zero
    private var dragPosition = CGPoint.zero
    private var dragHeld = false
    private lazy var pencil = PencilRecognizer(target: nil, action: nil)
    private lazy var pencilHover = UIHoverGestureRecognizer(target: self, action: #selector(hoverPencil(_:)))
    private lazy var motion = UIPanGestureRecognizer(target: self, action: #selector(movePointer(_:)))
    private lazy var primary = UITapGestureRecognizer(target: self, action: #selector(click(_:)))
    private lazy var secondary = UITapGestureRecognizer(target: self, action: #selector(click(_:)))
    private lazy var wheel = UIPanGestureRecognizer(target: self, action: #selector(scrollRemote(_:)))
    private lazy var drag = UILongPressGestureRecognizer(target: self, action: #selector(dragPointer(_:)))
    private lazy var physicalPointer = UIHoverGestureRecognizer(target: self, action: #selector(hover(_:)))
    private lazy var pointerPrimary = UITapGestureRecognizer(target: self, action: #selector(pointerClick(_:)))
    private lazy var pointerSecondary = UITapGestureRecognizer(target: self, action: #selector(pointerClick(_:)))
    private var remoteGestures: [UIGestureRecognizer] {
        [motion, primary, secondary, wheel, drag, physicalPointer, pointerPrimary, pointerSecondary]
    }

    init(video: VideoView, mouse: MouseLocking? = nil) {
        self.video = video
        self.mouse = mouse ?? MouseLock()
        super.init(frame: .zero)
        self.mouse.moved = { [weak self] x, y in self?.step(CGPoint(x: x, y: y)) }
        self.mouse.button = { [weak self] number, down in self?.input?.pointerEvent(.button(number, down)) }
        self.mouse.scrolled = { [weak self] x, y in self?.wheel(x, y) }
        delegate = self
        backgroundColor = .black
        clipsToBounds = true
        delaysContentTouches = false
        contentInsetAdjustmentBehavior = .never
        showsHorizontalScrollIndicator = false
        showsVerticalScrollIndicator = false
        accessibilityIdentifier = "viewerViewport"
        addSubview(canvas)
        canvas.addSubview(video)
        canvas.addSubview(touchscreen)
        pointerLayer.isHidden = true
        pointerLayer.contentsGravity = .resize
        canvas.layer.addSublayer(pointerLayer)
        addInteraction(UIPointerInteraction(delegate: self))
        touchscreen.isUserInteractionEnabled = false
        touchscreen.emit = { [weak self] id, phase, point in
            self?.input?.touch(id, phase, at: point) == true
        }
        let direct = NSNumber(value: UITouch.TouchType.direct.rawValue)
        let pointer = NSNumber(value: UITouch.TouchType.indirectPointer.rawValue)
        for recognizer in [motion, primary, secondary, wheel, drag] {
            recognizer.allowedTouchTypes = [direct]
        }
        motion.maximumNumberOfTouches = 1
        motion.require(toFail: drag)
        secondary.numberOfTouchesRequired = 2
        primary.require(toFail: secondary)
        wheel.minimumNumberOfTouches = 2
        wheel.maximumNumberOfTouches = 2
        drag.minimumPressDuration = 0.28
        pointerPrimary.allowedTouchTypes = [pointer]
        pointerPrimary.buttonMaskRequired = .primary
        pointerSecondary.allowedTouchTypes = [pointer]
        pointerSecondary.buttonMaskRequired = .secondary
        physicalPointer.allowedTouchTypes = [pointer]
        let pen = NSNumber(value: UITouch.TouchType.pencil.rawValue)
        for recognizer in [pencil, pencilHover] {
            recognizer.allowedTouchTypes = [pen]
            recognizer.isEnabled = false
            addGestureRecognizer(recognizer)
        }
        pencil.moved = { [weak self] touch in self?.draw(touch) }
        let taps = UIPencilInteraction()
        taps.delegate = self
        addInteraction(taps)
        for recognizer in remoteGestures {
            recognizer.delegate = self
            recognizer.isEnabled = false
            addGestureRecognizer(recognizer)
        }
    }

    required init?(coder: NSCoder) { return nil }

    func setPicture(pixels: CGSize, zoom: ViewerZoomRequest) {
        guard self.pixels != pixels || self.zoom != zoom || applied == nil else { return }
        self.pixels = pixels
        self.zoom = zoom
        setNeedsLayout()
    }

    func setControl(_ model: ViewerModel) {
        input = model
        let enabled = model.controlArmed && window != nil
        let direct = enabled && model.inputMode == .directTouch
        defer { showKeyboard(enabled && model.typing) }
        guard enabled != forwarding || direct != directTouch else { return }
        forwarding = enabled
        directTouch = direct
        panGestureRecognizer.minimumNumberOfTouches = enabled ? 3 : 1
        panGestureRecognizer.isEnabled = !direct
        // A pinch is always local. Pause control before zooming, so a remote
        // wheel or contact cannot begin on the same two-finger gesture.
        pinchGestureRecognizer?.isEnabled = !enabled
        for gesture in [motion, primary, secondary, wheel, drag] { gesture.isEnabled = enabled && !direct && model.trackpadAvailable }
        for gesture in [physicalPointer, pointerPrimary, pointerSecondary] { gesture.isEnabled = enabled && model.trackpadAvailable }
        for gesture in [pencil, pencilHover] { gesture.isEnabled = enabled && model.takesPen }
        touchscreen.isUserInteractionEnabled = direct
        if !direct { touchscreen.clear() }
        if enabled {
            cursor = CGPoint(x: 0.5, y: 0.5)
            placed = false
            _ = becomeFirstResponder()
        } else {
            dragHeld = false
            if keyboard.isFirstResponder { _ = keyboard.resignFirstResponder() }
            if isFirstResponder { _ = resignFirstResponder() }
        }
    }

    override var canBecomeFirstResponder: Bool { forwarding }

    override func resignFirstResponder() -> Bool {
        let released = super.resignFirstResponder()
        if released && forwarding && !handingOver { input?.pauseControl() }
        return released
    }

    /// The on-screen keyboard belongs to a text view of its own, which has the focus while it shows.
    private func showKeyboard(_ show: Bool) {
        guard show != keyboard.isFirstResponder else { return }
        if show {
            if keyboard.superview == nil {
                addSubview(keyboard)
                keyboard.pressed = { [weak self] presses, down in self?.handle(presses, down: down) ?? presses }
                keyboard.typed = { [weak self] old, new in self?.input?.type(new, replacing: old) }
                keyboard.closed = { [weak self] in self?.keyboardClosed() }
            }
            handingOver = true
            let shown = keyboard.becomeFirstResponder()
            handingOver = false
            if !shown { keyboardClosed() }
        } else {
            _ = keyboard.resignFirstResponder()
        }
    }

    private func keyboardClosed() {
        // Not while SwiftUI is updating this view
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            input?.setTyping(false)
            if forwarding && window != nil { _ = becomeFirstResponder() }
        }
    }

    /// Over the picture the host's pointer stands in for the iPad's.
    func pointerInteraction(_ interaction: UIPointerInteraction, styleFor region: UIPointerRegion) -> UIPointerStyle? {
        forwarding && pointerImage != nil ? .hidden() : nil
    }

    func pointerInteraction(_ interaction: UIPointerInteraction, regionFor request: UIPointerRegionRequest,
                            defaultRegion: UIPointerRegion) -> UIPointerRegion? {
        guard sourcePoint(request.location) != nil else { return nil }
        return UIPointerRegion(rect: convert(video.bounds, from: video))
    }

    /// Draws the host's pointer, and takes this device's mouse while a game has the host's.
    @objc func followPointer() {
        let source = input?.pointerSource
        guard let source, let p = source.pointer(), p.source.width > 0, p.source.height > 0 else {
            pointerLayer.isHidden = true
            letGo(at: nil)
            return
        }
        let host = p.x >= 0 && p.y >= 0 ? CGPoint(x: CGFloat(p.x) / p.source.width, y: CGFloat(p.y) / p.source.height) : nil
        let wanted = p.captured && forwarding && input?.mouseCanBeTaken == true
        if wanted, !taken, let window {
            (taken, steps, wheelSteps) = (true, .zero, .zero)
            mouse.take(in: window)
        } else if !wanted {
            letGo(at: host)
        }
        // While iPadOS holds the pointer its clicks come from the mouse itself.
        for gesture in [pointerPrimary, pointerSecondary] {
            gesture.isEnabled = forwarding && input?.trackpadAvailable == true && !(taken && mouse.held)
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        if p.shapeID != 0, p.shapeID != pointerImage?.id, let image = source.pointerImage(p.shapeID) {
            pointerImage = image
            pointerLayer.contents = image.image
        }
        guard p.visible, !taken, let image = pointerImage, image.id == p.shapeID,
              let at = forwarding && !directTouch && placed ? cursor : host else {
            pointerLayer.isHidden = true
            return
        }
        let size = video.bounds.size
        let (sx, sy) = (size.width / p.source.width, size.height / p.source.height)
        pointerLayer.frame = CGRect(x: at.x * size.width - image.hotspot.x * sx, y: at.y * size.height - image.hotspot.y * sy,
                                    width: image.size.width * sx, height: image.size.height * sy)
        pointerLayer.isHidden = false
    }

    var drawnPointer: CGRect? { pointerLayer.isHidden ? nil : pointerLayer.frame }

    /// Gives the mouse back, with the pointer where the host shows it again.
    private func letGo(at host: CGPoint?) {
        guard taken else { return }
        taken = false
        mouse.letGo()
        if let host { cursor = host }
    }

    /// Moves the game's mouse by `delta` of the host's pixels, keeping what's left of one.
    private func step(_ delta: CGPoint) {
        guard taken else { return }
        steps = CGPoint(x: steps.x + delta.x, y: steps.y + delta.y)
        let whole = CGPoint(x: steps.x.rounded(.towardZero), y: steps.y.rounded(.towardZero))
        guard whole != .zero else { return }
        steps = CGPoint(x: steps.x - whole.x, y: steps.y - whole.y)
        input?.pointerEvent(.move(Int32(clamping: Int(whole.x)), Int32(clamping: Int(whole.y))))
    }

    private func wheel(_ x: CGFloat, _ y: CGFloat) {
        guard taken else { return }
        wheelSteps = CGPoint(x: wheelSteps.x + x * 12, y: wheelSteps.y + y * 12)
        let whole = CGPoint(x: wheelSteps.x.rounded(.towardZero), y: wheelSteps.y.rounded(.towardZero))
        guard whole != .zero else { return }
        wheelSteps = CGPoint(x: wheelSteps.x - whole.x, y: wheelSteps.y - whole.y)
        input?.pointerEvent(.scroll(Int32(clamping: Int(whole.x)), Int32(clamping: Int(whole.y))))
    }

    /// Puts the host's pointer at `cursor`. A game that took the mouse has no use for a place.
    private func place() -> Bool {
        if taken { return true }
        guard input?.point(x: cursor.x, y: cursor.y) == true else { return false }
        placed = true
        return true
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        everyRefresh?.invalidate()
        everyRefresh = nil
        if window != nil {
            everyRefresh = CADisplayLink(target: WeakTarget(self), selector: #selector(WeakTarget.fire))
            everyRefresh?.add(to: .main, forMode: .common)
        } else {
            letGo(at: nil)
        }
        if window == nil { input?.pauseControl() }
        if let input { setControl(input) }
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
        let remaining = handle(presses, down: false)
        if !remaining.isEmpty { super.pressesCancelled(remaining, with: event) }
    }

    private func handle(_ presses: Set<UIPress>, down: Bool) -> Set<UIPress> {
        guard forwarding, let input, input.controlArmed else { return presses }
        return presses.filter { press in
            guard let key = press.key, let code = evdevCode(for: key) else { return true }
            if down, key.releasesControl { input.pauseControl(); return false }
            // Leave application switching, system search and window commands to iOS.
            let reserved: Set<UIKeyboardHIDUsage> = [.keyboardTab, .keyboardSpacebar, .keyboardH, .keyboardM, .keyboardQ]
            if down, key.modifierFlags.contains(.command), reserved.contains(key.keyCode) {
                input.pauseControl()
                return true
            }
            input.key(code, down: down)
            return false
        }
    }

    override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        guard remoteGestures.contains(where: { $0 === gestureRecognizer }) else {
            return super.gestureRecognizerShouldBegin(gestureRecognizer)
        }
        return forwarding && sourcePoint(gestureRecognizer.location(in: self)) != nil
    }

    private func sourcePoint(_ point: CGPoint) -> CGPoint? {
        let local = video.convert(point, from: self)
        guard video.bounds.contains(local), video.bounds.width > 0, video.bounds.height > 0 else { return nil }
        return CGPoint(x: local.x / video.bounds.width, y: local.y / video.bounds.height)
    }

    /// The pencil on the picture, or lifted from it. One that stays near hovers again at once.
    private func draw(_ touch: UITouch?) {
        guard let touch else { input?.pen(ViewerPen(), at: nil); return }
        guard video.bounds.width > 0, video.bounds.height > 0 else { return }
        let local = touch.preciseLocation(in: video)
        var pen = ViewerPen(touching: true)
        if touch.maximumPossibleForce > 0 {
            pen.pressure = UInt16((min(1, max(0, touch.force / touch.maximumPossibleForce)) * 65535).rounded())
        }
        (pen.tiltX, pen.tiltY) = ViewerPen.tilt(altitude: touch.altitudeAngle, azimuth: touch.azimuthAngle(in: video))
        // A stroke past the edge goes on along it.
        input?.pen(pen, at: CGPoint(x: min(1, max(0, local.x / video.bounds.width)), y: min(1, max(0, local.y / video.bounds.height))))
    }

    @objc private func hoverPencil(_ gesture: UIHoverGestureRecognizer) {
        guard gesture.state == .began || gesture.state == .changed, let point = sourcePoint(gesture.location(in: self)) else {
            input?.pen(ViewerPen(), at: nil)
            return
        }
        var pen = ViewerPen()
        if #available(iOS 16.4, *) {
            (pen.tiltX, pen.tiltY) = ViewerPen.tilt(altitude: gesture.altitudeAngle, azimuth: gesture.azimuthAngle(in: video))
        }
        input?.pen(pen, at: point)
    }

    @objc private func movePointer(_ gesture: UIPanGestureRecognizer) {
        guard gesture.state == .changed else { return }
        let delta = gesture.translation(in: video)
        gesture.setTranslation(.zero, in: video)
        move(by: delta)
    }

    private func move(by delta: CGPoint) {
        guard video.bounds.width > 0, video.bounds.height > 0 else { return }
        if taken {
            step(CGPoint(x: delta.x * pixels.width / video.bounds.width, y: delta.y * pixels.height / video.bounds.height))
            return
        }
        let proposed = CGPoint(x: min(1, max(0, cursor.x + delta.x / video.bounds.width)),
                               y: min(1, max(0, cursor.y + delta.y / video.bounds.height)))
        // Continue integrating inside a composite gap; clicks stay blocked
        // until the virtual trackpad cursor reaches an actual display.
        cursor = proposed
        _ = place()
    }

    @objc private func click(_ gesture: UITapGestureRecognizer) {
        guard place() else { return }
        sendClick(gesture === secondary ? 1 : 0)
    }

    @objc private func pointerClick(_ gesture: UITapGestureRecognizer) {
        guard let point = sourcePoint(gesture.location(in: self)) else { return }
        if !taken { cursor = point }
        guard place() else { return }
        sendClick(gesture === pointerSecondary ? 1 : 0)
    }

    private func sendClick(_ number: UInt8) {
        input?.pointerEvent(.button(number, true))
        input?.pointerEvent(.button(number, false))
    }

    @objc private func hover(_ gesture: UIHoverGestureRecognizer) {
        guard !taken, let point = sourcePoint(gesture.location(in: self)) else { return }
        cursor = point
        _ = place()
    }

    @objc private func scrollRemote(_ gesture: UIPanGestureRecognizer) {
        guard gesture.state == .changed else { return }
        let value = gesture.translation(in: self)
        gesture.setTranslation(.zero, in: self)
        guard place() else { return }
        input?.pointerEvent(.scroll(Int32(clamping: Int(-value.x * 6)), Int32(clamping: Int(value.y * 6))))
    }

    @objc private func dragPointer(_ gesture: UILongPressGestureRecognizer) {
        let location = gesture.location(in: video)
        switch gesture.state {
        case .began:
            guard place() else { return }
            dragPosition = location
            dragHeld = true
            input?.pointerEvent(.button(0, true))
        case .changed where dragHeld:
            move(by: CGPoint(x: location.x - dragPosition.x, y: location.y - dragPosition.y))
            dragPosition = location
        case .ended, .cancelled, .failed:
            if dragHeld { input?.pointerEvent(.button(0, false)); dragHeld = false }
        default: break
        }
    }

    /// The viewport's size in pixels whenever it changes
    var onPixels: ((CGSize) -> Void)?
    private var reportedPixels: CGSize?

    override func layoutSubviews() {
        super.layoutSubviews()
        let scale = window?.screen.scale ?? max(1, traitCollection.displayScale)
        let room = CGSize(width: bounds.width * scale, height: bounds.height * scale)
        if room != reportedPixels, room.width > 0, room.height > 0 {
            reportedPixels = room
            // After this layout pass, not inside a SwiftUI update.
            DispatchQueue.main.async { [weak self] in self?.onPixels?(room) }
        }
        let resized = bounds.size != laidOutBounds || pixels != laidOutPixels || laidOutScale != scale
        if resized {
            let fit = ViewerViewportGeometry.fit(pixels, in: bounds.size)
            guard !fit.isEmpty else { return }
            laidOutBounds = bounds.size
            laidOutPixels = pixels
            laidOutScale = scale
            setZoomScale(1, animated: false)
            canvas.frame = CGRect(origin: .zero, size: fit.size)
            video.frame = canvas.bounds
            touchscreen.frame = canvas.bounds
            contentSize = fit.size
            actualZoom = ViewerViewportGeometry.actualPixelZoom(pixels: pixels, fitted: fit.size, screenScale: scale)
            minimumZoomScale = min(1, actualZoom)
            maximumZoomScale = max(6, actualZoom)
        }
        if resized || applied != zoom.id {
            applied = zoom.id
            setZoomScale(zoom.mode == .fit ? 1 : actualZoom, animated: false)
            centerSmallPicture()
            let x = contentSize.width > bounds.width ? (contentSize.width - bounds.width) / 2 : -contentInset.left
            let y = contentSize.height > bounds.height ? (contentSize.height - bounds.height) / 2 : -contentInset.top
            setContentOffset(CGPoint(x: x, y: y), animated: false)
        }
    }

    func viewForZooming(in scrollView: UIScrollView) -> UIView? { canvas }
    func scrollViewDidZoom(_ scrollView: UIScrollView) { centerSmallPicture() }

    private func centerSmallPicture() {
        let x = max(0, (bounds.width - contentSize.width) / 2)
        let y = max(0, (bounds.height - contentSize.height) / 2)
        let inset = UIEdgeInsets(top: y, left: x, bottom: y, right: x)
        if contentInset != inset { contentInset = inset }
        accessibilityValue = "\(Int(zoomScale * 100)) percent"
    }
}

private final class ViewerTouchSurface: UIView {
    private struct Contact {
        let id: UInt8
        var last: CGPoint
    }
    private var contacts: [ObjectIdentifier: Contact] = [:]
    var emit: ((UInt8, ViewerTouchPhase, CGPoint) -> Bool)?

    init() {
        super.init(frame: .zero)
        isMultipleTouchEnabled = true
        backgroundColor = .clear
    }

    required init?(coder: NSCoder) { return nil }
    func clear() { contacts.removeAll() }

    private func normalized(_ touch: UITouch) -> CGPoint? {
        let point = touch.location(in: self)
        guard bounds.width > 0, bounds.height > 0, bounds.contains(point) else { return nil }
        return CGPoint(x: point.x / bounds.width, y: point.y / bounds.height)
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches where touch.type == .direct {
            guard let point = normalized(touch),
                  let id = (UInt8(0)..<UInt8(10)).first(where: { id in !contacts.values.contains { $0.id == id } }),
                  emit?(id, .down, point) == true else { continue }
            contacts[ObjectIdentifier(touch)] = Contact(id: id, last: point)
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            let key = ObjectIdentifier(touch)
            guard var contact = contacts[key], let point = normalized(touch),
                  emit?(contact.id, .move, point) == true else { continue }
            contact.last = point
            contacts[key] = contact
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            guard let contact = contacts.removeValue(forKey: ObjectIdentifier(touch)) else { continue }
            // End at the last authorized point if the finger left the picture
            // or crossed into a hole between displays.
            if let point = normalized(touch), emit?(contact.id, .up, point) == true { continue }
            _ = emit?(contact.id, .up, contact.last)
        }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        touchesEnded(touches, with: event)
    }
}

/// Gives every reading of a pencil on the picture, and nil when it lifts.
private final class PencilRecognizer: UIGestureRecognizer {
    var moved: ((UITouch?) -> Void)?
    private var tracked: UITouch?

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        guard tracked == nil, let touch = touches.first else { return }
        tracked = touch
        state = .began
        moved?(touch)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent) {
        guard let tracked, touches.contains(tracked) else { return }
        for touch in event.coalescedTouches(for: tracked) ?? [tracked] { moved?(touch) }
        state = .changed
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent) { lift(touches, .ended) }
    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent) { lift(touches, .cancelled) }

    private func lift(_ touches: Set<UITouch>, _ end: UIGestureRecognizer.State) {
        guard let tracked, touches.contains(tracked) else { return }
        self.tracked = nil
        moved?(nil)
        state = end
    }

    override func reset() { tracked = nil }
}

/// Takes what the on-screen keyboard types, corrects, dictates or picks, and passes each change on.
/// It keeps the last line, so the keyboard can correct a word it has already typed.
final class RemoteKeyboard: UITextView, UITextViewDelegate {
    var typed: ((String, String) -> Void)?
    var pressed: ((Set<UIPress>, Bool) -> Set<UIPress>)?
    var closed: (() -> Void)?
    private var sent = ""

    init() {
        super.init(frame: CGRect(x: 0, y: 0, width: 1, height: 1), textContainer: nil)
        delegate = self
        alpha = 0.02
        tintColor = .clear
        isScrollEnabled = false
        isUserInteractionEnabled = false
        autocapitalizationType = .none
        smartQuotesType = .no
        smartDashesType = .no
        smartInsertDeleteType = .no
        accessibilityElementsHidden = true
    }

    required init?(coder: NSCoder) { return nil }

    override func resignFirstResponder() -> Bool {
        let released = super.resignFirstResponder()
        if released {
            clear()
            closed?()
        }
        return released
    }

    func textViewDidChange(_ textView: UITextView) {
        let now = text ?? ""
        typed?(sent, now)
        sent = now
        // Composing text, as for Japanese, must stay until it is chosen.
        if markedTextRange == nil, now.hasSuffix("\n") || (now.count > 200 && now.hasSuffix(" ")) { clear() }
    }

    override func deleteBackward() {
        if text.isEmpty { typed?("", "\u{8}") } else { super.deleteBackward() }
    }

    private func clear() {
        text = ""
        sent = ""
    }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        let remaining = pressed?(presses, true) ?? presses
        if !remaining.isEmpty { super.pressesBegan(remaining, with: event) }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        let remaining = pressed?(presses, false) ?? presses
        if !remaining.isEmpty { super.pressesEnded(remaining, with: event) }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        let remaining = pressed?(presses, false) ?? presses
        if !remaining.isEmpty { super.pressesCancelled(remaining, with: event) }
    }
}

extension ViewerViewport: UIPencilInteractionDelegate {
    /// A double tap on the pencil turns the eraser on or off.
    func pencilInteractionDidTap(_ interaction: UIPencilInteraction) {
        if forwarding { input?.erasing.toggle() }
    }
}

/// A display link holds on to its target, so this stands between it and the view.
private final class WeakTarget: NSObject {
    private weak var viewport: ViewerViewport?
    init(_ viewport: ViewerViewport) { self.viewport = viewport }
    @MainActor @objc func fire() { viewport?.followPointer() }
}
