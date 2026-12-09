import Foundation
import GameController

struct ViewerGamepadState: Equatable, Sendable {
    let buttons: UInt32
    let lx, ly, rx, ry: Int16
    let lt, rt: UInt8

    var neutral: Bool { buttons == 0 && lx == 0 && ly == 0 && rx == 0 && ry == 0 && lt == 0 && rt == 0 }

    static func read(_ pad: GCExtendedGamepad) -> Self {
        let buttons = [pad.buttonA.isPressed, pad.buttonB.isPressed, pad.buttonX.isPressed, pad.buttonY.isPressed,
                       pad.leftShoulder.isPressed, pad.rightShoulder.isPressed, pad.buttonOptions?.isPressed ?? false,
                       pad.buttonMenu.isPressed, pad.buttonHome?.isPressed ?? false,
                       pad.leftThumbstickButton?.isPressed ?? false, pad.rightThumbstickButton?.isPressed ?? false,
                       pad.dpad.up.isPressed, pad.dpad.down.isPressed, pad.dpad.left.isPressed, pad.dpad.right.isPressed]
        let mask = buttons.enumerated().reduce(UInt32(0)) { $0 | ($1.element ? 1 << $1.offset : 0) }
        func axis(_ value: Float) -> Int16 {
            guard value.isFinite, abs(value) > 0.05 else { return 0 }
            return Int16(max(-1, min(1, value)) * 32767)
        }
        func trigger(_ value: Float) -> UInt8 {
            guard value.isFinite, value > 0.02 else { return 0 }
            return UInt8(min(1, value) * 255)
        }
        return .init(buttons: mask, lx: axis(pad.leftThumbstick.xAxis.value), ly: axis(pad.leftThumbstick.yAxis.value),
                     rx: axis(pad.rightThumbstick.xAxis.value), ry: axis(pad.rightThumbstick.yAxis.value),
                     lt: trigger(pad.leftTrigger.value), rt: trigger(pad.rightTrigger.value))
    }
}

/// One binding per armed session. Old callbacks cannot attach to a new session
/// or a new controller that reused the same numeric ID.
@MainActor
final class ViewerGamepadInput {
    private struct Attachment {
        let id: UInt8
        let token: UUID
        let pad: GCExtendedGamepad
        var waitForNeutral: Bool
        var last: ViewerGamepadState?
    }

    private let emit: (ViewerInputEvent) -> Void
    private var attachments: [ObjectIdentifier: Attachment] = [:]
    private var observers: [NSObjectProtocol] = []

    init(emit: @escaping (ViewerInputEvent) -> Void) { self.emit = emit }

    func start() {
        guard observers.isEmpty else { return }
        let center = NotificationCenter.default
        observers = [
            center.addObserver(forName: .GCControllerDidConnect, object: nil, queue: .main) { [weak self] notice in
                MainActor.assumeIsolated {
                    if let controller = notice.object as? GCController { self?.attach(controller) }
                }
            },
            center.addObserver(forName: .GCControllerDidDisconnect, object: nil, queue: .main) { [weak self] notice in
                MainActor.assumeIsolated {
                    if let controller = notice.object as? GCController { self?.detach(controller) }
                }
            }
        ]
        GCController.controllers().forEach(attach)
    }

    func stop() {
        observers.forEach(NotificationCenter.default.removeObserver)
        observers.removeAll()
        for attachment in attachments.values { attachment.pad.valueChangedHandler = nil }
        attachments.removeAll()
    }

    deinit { observers.forEach(NotificationCenter.default.removeObserver) }

    private func attach(_ controller: GCController) {
        let key = ObjectIdentifier(controller)
        guard !observers.isEmpty, attachments[key] == nil, let pad = controller.extendedGamepad,
              let id = (UInt8(0)..<UInt8(4)).first(where: { id in !attachments.values.contains { $0.id == id } }) else { return }
        let token = UUID()
        controller.handlerQueue = .main
        attachments[key] = .init(id: id, token: token, pad: pad, waitForNeutral: !ViewerGamepadState.read(pad).neutral)
        pad.valueChangedHandler = { [weak self] pad, _ in
            MainActor.assumeIsolated { self?.forward(ViewerGamepadState.read(pad), key: key, token: token) }
        }
    }

    private func detach(_ controller: GCController) {
        guard let attachment = attachments.removeValue(forKey: ObjectIdentifier(controller)) else { return }
        attachment.pad.valueChangedHandler = nil
        if attachment.last != nil { emit(.gamepadDisconnected(attachment.id)) }
    }

    private func forward(_ state: ViewerGamepadState, key: ObjectIdentifier, token: UUID) {
        guard var attachment = attachments[key], attachment.token == token else { return }
        if attachment.waitForNeutral {
            if state.neutral { attachment.waitForNeutral = false; attachments[key] = attachment }
            return
        }
        if attachment.last == state || (attachment.last == nil && state.neutral) { return }
        attachment.last = state
        attachments[key] = attachment
        emit(.gamepad(attachment.id, state))
    }
}
