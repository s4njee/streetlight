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
final class ViewerViewport: UIScrollView, UIScrollViewDelegate, UIGestureRecognizerDelegate {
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

    init(video: VideoView) {
        self.video = video
        super.init(frame: .zero)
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

    override func didMoveToWindow() {
        super.didMoveToWindow()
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
        let proposed = CGPoint(x: min(1, max(0, cursor.x + delta.x / video.bounds.width)),
                               y: min(1, max(0, cursor.y + delta.y / video.bounds.height)))
        // Continue integrating inside a composite gap; clicks stay blocked
        // until the virtual trackpad cursor reaches an actual display.
        cursor = proposed
        _ = input?.point(x: cursor.x, y: cursor.y)
    }

    @objc private func click(_ gesture: UITapGestureRecognizer) {
        guard input?.point(x: cursor.x, y: cursor.y) == true else { return }
        sendClick(gesture === secondary ? 1 : 0)
    }

    @objc private func pointerClick(_ gesture: UITapGestureRecognizer) {
        guard let point = sourcePoint(gesture.location(in: self)),
              input?.point(x: point.x, y: point.y) == true else { return }
        cursor = point
        sendClick(gesture === pointerSecondary ? 1 : 0)
    }

    private func sendClick(_ number: UInt8) {
        input?.pointerEvent(.button(number, true))
        input?.pointerEvent(.button(number, false))
    }

    @objc private func hover(_ gesture: UIHoverGestureRecognizer) {
        guard let point = sourcePoint(gesture.location(in: self)) else { return }
        cursor = point
        _ = input?.point(x: point.x, y: point.y)
    }

    @objc private func scrollRemote(_ gesture: UIPanGestureRecognizer) {
        guard gesture.state == .changed else { return }
        let value = gesture.translation(in: self)
        gesture.setTranslation(.zero, in: self)
        guard input?.point(x: cursor.x, y: cursor.y) == true else { return }
        input?.pointerEvent(.scroll(Int32(clamping: Int(-value.x * 6)), Int32(clamping: Int(value.y * 6))))
    }

    @objc private func dragPointer(_ gesture: UILongPressGestureRecognizer) {
        let location = gesture.location(in: video)
        switch gesture.state {
        case .began:
            guard input?.point(x: cursor.x, y: cursor.y) == true else { return }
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
