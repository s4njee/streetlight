import CoreHaptics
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

/// What one controller's motors should do now, replacing its last command.
struct ViewerRumble: Equatable, Sendable {
    let id: UInt8
    /// The strong and weak motors, at full strength at 65535.
    let low, high: UInt16
    let durationMs: UInt16

    var lowIntensity: Float { Float(low) / 65535 }
    var highIntensity: Float { Float(high) / 65535 }
    var duration: TimeInterval { Double(durationMs) / 1000 }
}

/// Plays rumble on one controller. The host renews a command while a game keeps the motors
/// running, so after any haptics failure the next command simply starts over.
@MainActor
final class ViewerRumbleMotors {
    private final class Motor {
        private let engine: CHHapticEngine
        private let sharpness: Float
        private var player: CHHapticPatternPlayer?

        init?(_ haptics: GCDeviceHaptics, _ locality: GCHapticsLocality, sharpness: Float) {
            guard let engine = haptics.createEngine(withLocality: locality) else { return nil }
            engine.playsHapticsOnly = true
            do { try engine.start() } catch { return nil }
            self.engine = engine
            self.sharpness = sharpness
        }

        deinit { engine.stop() }

        func set(_ intensity: Float, for duration: TimeInterval) throws {
            let previous = player
            player = nil
            // Start the new level before ending the old one, so a renewal has no gap.
            defer { try? previous?.stop(atTime: CHHapticTimeImmediate) }
            guard intensity > 0, duration > 0 else { return }
            let event = CHHapticEvent(eventType: .hapticContinuous, parameters: [
                .init(parameterID: .hapticIntensity, value: intensity),
                .init(parameterID: .hapticSharpness, value: sharpness)
            ], relativeTime: 0, duration: duration)
            let next = try engine.makePlayer(with: CHHapticPattern(events: [event], parameters: []))
            try next.start(atTime: CHHapticTimeImmediate)
            player = next
        }
    }

    private weak var controller: GCController?
    private var strong: Motor?
    private var weakMotor: Motor?

    init(_ controller: GCController?) { self.controller = controller }

    func play(_ rumble: ViewerRumble) {
        let stopping = rumble.low == 0 && rumble.high == 0
        if strong == nil {
            guard !stopping, let haptics = controller?.haptics else { return }
            if haptics.supportedLocalities.isSuperset(of: [.leftHandle, .rightHandle]) {
                strong = Motor(haptics, .leftHandle, sharpness: 0.1)
                weakMotor = Motor(haptics, .rightHandle, sharpness: 0.7)
            } else {
                strong = Motor(haptics, .default, sharpness: 0.3)
            }
        }
        do {
            if let weakMotor {
                try strong?.set(rumble.lowIntensity, for: rumble.duration)
                try weakMotor.set(rumble.highIntensity, for: rumble.duration)
            } else {
                try strong?.set(max(rumble.lowIntensity, rumble.highIntensity), for: rumble.duration)
            }
        } catch { stop() }
    }

    func stop() {
        strong = nil
        weakMotor = nil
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
        let motors: ViewerRumbleMotors
    }

    private let emit: (ViewerInputEvent) -> Void
    private let rumble: () -> [ViewerRumble]
    private var rumblePoll: Task<Void, Never>?
    private var attachments: [ObjectIdentifier: Attachment] = [:]
    private var observers: [NSObjectProtocol] = []
    /// The number the on-screen controller has (GAME-6)
    private var onScreen: UInt8?

    init(emit: @escaping (ViewerInputEvent) -> Void, rumble: @escaping () -> [ViewerRumble] = { [] }) {
        self.emit = emit
        self.rumble = rumble
    }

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
        rumblePoll = Task { [weak self] in
            while !Task.isCancelled {
                self?.playRumble()
                try? await Task.sleep(for: .milliseconds(15))
            }
        }
    }

    private func playRumble() {
        guard !attachments.isEmpty else { return }
        for command in rumble() {
            attachments.values.first { $0.id == command.id }?.motors.play(command)
        }
    }

    /// A number for the on-screen controller that no other has, or nil when four are connected.
    func numberOnScreen() -> UInt8? {
        if onScreen == nil { onScreen = (UInt8(0)..<UInt8(4)).last { id in !attachments.values.contains { $0.id == id } } }
        return onScreen
    }

    /// The on-screen controller is gone.
    func leaveScreen() {
        guard let id = onScreen else { return }
        onScreen = nil
        emit(.gamepadDisconnected(id))
    }

    func stop() {
        onScreen = nil
        observers.forEach(NotificationCenter.default.removeObserver)
        observers.removeAll()
        rumblePoll?.cancel()
        rumblePoll = nil
        for attachment in attachments.values {
            attachment.pad.valueChangedHandler = nil
            attachment.motors.stop()
        }
        attachments.removeAll()
    }

    deinit {
        rumblePoll?.cancel()
        observers.forEach(NotificationCenter.default.removeObserver)
    }

    private func attach(_ controller: GCController) {
        let key = ObjectIdentifier(controller)
        guard !observers.isEmpty, attachments[key] == nil, let pad = controller.extendedGamepad,
              let id = (UInt8(0)..<UInt8(4)).first(where: { id in id != onScreen && !attachments.values.contains { $0.id == id } }) else { return }
        let token = UUID()
        controller.handlerQueue = .main
        attachments[key] = .init(id: id, token: token, pad: pad, waitForNeutral: !ViewerGamepadState.read(pad).neutral,
                                  motors: .init(controller))
        pad.valueChangedHandler = { [weak self] pad, _ in
            MainActor.assumeIsolated { self?.forward(ViewerGamepadState.read(pad), key: key, token: token) }
        }
    }

    private func detach(_ controller: GCController) {
        guard let attachment = attachments.removeValue(forKey: ObjectIdentifier(controller)) else { return }
        attachment.pad.valueChangedHandler = nil
        attachment.motors.stop()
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
