import AppKit
import ApplicationServices

enum MacPermissions {
    static var consoleIsActive: Bool {
        guard let state = CGSessionCopyCurrentDictionary() as? [String: Any] else { return false }
        return state[kCGSessionOnConsoleKey as String] as? Bool == true
            && state[kCGSessionLoginDoneKey as String] as? Bool == true
            && state["CGSSessionScreenIsLocked"] as? Bool != true
    }

    static var canView: Bool { CGPreflightScreenCaptureAccess() && consoleIsActive }
    static var canControl: Bool { CGPreflightPostEventAccess() && consoleIsActive }
}

/// Serialized by the bridge. Never posts into the login or lock screen.
final class MacHostInput {
    private static let eventMarker: Int64 = 0x5354_4c54_484f_5354

    static func isRelayed(_ event: NSEvent) -> Bool {
        event.cgEvent?.getIntegerValueField(.eventSourceUserData) == eventMarker
    }

    static func markRelayed(_ event: CGEvent) {
        event.setIntegerValueField(.eventSourceUserData, value: eventMarker)
    }
    private let displays: [MacDisplay]
    private let bounds: CGRect
    private var validPoint = false
    private let source = CGEventSource(stateID: .privateState)
    private var keys = Set<CGKeyCode>()
    private var buttons = Set<UInt32>()
    private var point: CGPoint
    private var scrollRemainder = (x: 0, y: 0)

    private static let map = Dictionary(DesktopKeys.evdev.map { ($0.value, $0.key) }, uniquingKeysWith: min)
    private static let modifier: [CGKeyCode: CGEventFlags] = [54:.maskCommand, 55:.maskCommand, 56:.maskShift,
        58:.maskAlternate, 59:.maskControl, 60:.maskShift, 61:.maskAlternate, 62:.maskControl]

    init(_ displays: [MacDisplay]) {
        self.displays = displays
        bounds = displays.reduce(CGRect.null) { $0.union($1.bounds) }
        let rect = displays[0].bounds
        point = CGPoint(x: rect.midX, y: rect.midY)
    }

    func deliver(_ kind: UInt32, _ a: Int32, _ b: Int32) {
        guard displays.allSatisfy({ CGDisplayIsActive($0.id) != 0 && CGDisplayBounds($0.id) == $0.bounds })
            else { releaseAll(); return }
        switch kind {
        case 0:
            guard let linuxKey = UInt16(exactly: a), let key = Self.map[linuxKey] else { return }
            postKey(key, down: b != 0)
        case 1:
            let proposed = Self.displayPoint(a, b, in: bounds)
            validPoint = displays.contains { $0.bounds.contains(proposed) }
            if validPoint { point = proposed; move() }
        case 2:
            guard displays.count == 1 else { return }
            point.x = min(bounds.maxX - 1, max(bounds.minX, point.x + CGFloat(a)))
            point.y = min(bounds.maxY - 1, max(bounds.minY, point.y + CGFloat(b)))
            validPoint = true
            move()
        case 3:
            guard (0...4).contains(a), b == 0 || validPoint else { return }
            postButton(UInt32(a), down: b != 0)
        case 4:
            guard validPoint else { return }
            // Streetlight wheel messages use 120 units per notch; keep fractional movement.
            scrollRemainder.x += Int(a.clamped(to: -1200...1200))
            scrollRemainder.y += Int(b.clamped(to: -1200...1200))
            let x = scrollRemainder.x / 8, y = scrollRemainder.y / 8
            scrollRemainder.x %= 8
            scrollRemainder.y %= 8
            if x != 0 || y != 0 {
                let event = CGEvent(scrollWheelEvent2Source: source, units: .pixel, wheelCount: 2,
                                    wheel1: Int32(y), wheel2: Int32(x), wheel3: 0)
                event?.location = point
                post(event)
            }
        default: break
        }
    }

    static func displayPoint(_ x: Int32, _ y: Int32, in rect: CGRect) -> CGPoint {
        CGPoint(x: rect.minX + CGFloat(x.clamped(to: 0...65535)) * max(0, rect.width - 1) / 65535,
                y: rect.minY + CGFloat(y.clamped(to: 0...65535)) * max(0, rect.height - 1) / 65535)
    }

    func releaseAll() {
        if MacPermissions.canControl {
            for button in buttons.sorted() { postButton(button, down: false) }
            for key in keys.sorted() { postKey(key, down: false) }
        }
        keys.removeAll()
        buttons.removeAll()
        scrollRemainder = (0, 0)
        validPoint = false
    }

    private func post(_ event: CGEvent?) {
        guard let event else { return }
        event.flags = keys.compactMap { Self.modifier[$0] }.reduce([]) { $0.union($1) }
        Self.markRelayed(event)
        event.post(tap: .cgSessionEventTap)
    }

    private func postKey(_ key: CGKeyCode, down: Bool) {
        let changed = down ? keys.insert(key).inserted : keys.remove(key) != nil
        guard changed else { return }
        let event = CGEvent(keyboardEventSource: source, virtualKey: key, keyDown: down)
        if Self.modifier[key] != nil { event?.type = .flagsChanged }
        post(event)
    }

    private func postButton(_ button: UInt32, down: Bool) {
        let changed = down ? buttons.insert(button).inserted : buttons.remove(button) != nil
        guard changed else { return }
        let which = CGMouseButton(rawValue: button) ?? .center
        let event: CGEventType = switch (which, down) {
        case (.left, true): .leftMouseDown
        case (.left, false): .leftMouseUp
        case (.right, true): .rightMouseDown
        case (.right, false): .rightMouseUp
        case (_, true): .otherMouseDown
        case (_, false): .otherMouseUp
        }
        mouse(event, which, number: button)
    }

    private func move() {
        if buttons.contains(0) { mouse(.leftMouseDragged, .left) }
        else if buttons.contains(1) { mouse(.rightMouseDragged, .right) }
        else if let raw = buttons.min() { mouse(.otherMouseDragged, CGMouseButton(rawValue: raw) ?? .center, number: raw) }
        else { mouse(.mouseMoved, .left) }
    }

    private func mouse(_ type: CGEventType, _ button: CGMouseButton, number: UInt32? = nil) {
        let event = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: point, mouseButton: button)
        if let number { event?.setIntegerValueField(.mouseEventButtonNumber, value: Int64(number)) }
        event?.setIntegerValueField(.mouseEventClickState, value: 1)
        post(event)
    }
}

private extension Int32 {
    func clamped(to range: ClosedRange<Int32>) -> Int32 { Swift.min(range.upperBound, Swift.max(range.lowerBound, self)) }
}
