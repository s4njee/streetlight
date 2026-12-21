import CoreHaptics
import Foundation
import GameController

/// One controller's buttons, sticks and triggers, in the shared core's layout (`pad_buttons`).
struct ControllerState: Equatable {
    var buttons: UInt32
    var lx, ly, rx, ry: Int16
    var lt, rt: UInt8

    var neutral: Bool { buttons == 0 && lx == 0 && ly == 0 && rx == 0 && ry == 0 && lt == 0 && rt == 0 }

    static let touchpadButton: UInt32 = 1 << 15

    static func read(_ pad: GCExtendedGamepad) -> Self {
        let pressed = [pad.buttonA.isPressed, pad.buttonB.isPressed, pad.buttonX.isPressed, pad.buttonY.isPressed,
                       pad.leftShoulder.isPressed, pad.rightShoulder.isPressed, pad.buttonOptions?.isPressed ?? false,
                       pad.buttonMenu.isPressed, pad.buttonHome?.isPressed ?? false,
                       pad.leftThumbstickButton?.isPressed ?? false, pad.rightThumbstickButton?.isPressed ?? false,
                       pad.dpad.up.isPressed, pad.dpad.down.isPressed, pad.dpad.left.isPressed, pad.dpad.right.isPressed]
        var mask = pressed.enumerated().reduce(UInt32(0)) { $0 | ($1.element ? 1 << $1.offset : 0) }
        if let dualSense = pad as? GCDualSenseGamepad, dualSense.touchpadButton.isPressed { mask |= touchpadButton }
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

/// What the host presents a controller as.
enum ControllerKind: UInt8 { case xbox = 0, dualSense = 1, dualSenseEdge = 2 }

/// What one controller's motors should do now, replacing its last command.
struct ControllerRumble: Equatable {
    let id: UInt8
    /// The strong and weak motors, at full strength at 65535
    let low, high: UInt16
    let durationMs: UInt16
}

/// The light bar and player lights (five bits, lowest leftmost) a game set.
struct ControllerLight: Equatable {
    let id: UInt8
    let red, green, blue, player: UInt8

    /// The player number the lights show, as the kernel sets them for players 1 to 4.
    var playerIndex: GCControllerPlayerIndex {
        switch player { case 0x04: .index1; case 0x0A: .index2; case 0x15: .index3; case 0x1B: .index4; default: .indexUnset }
    }
}

/// Where controller input goes: the shared core's `sl_input_pad_*` calls.
protocol ControllerPeer: AnyObject {
    /// The host can present a DualSense, with motion, touchpad, light bar and battery.
    var presentsDualSense: Bool { get }
    func padState(_ kind: ControllerKind, _ id: UInt8, _ state: ControllerState)
    /// Gyro in rad/s and acceleration in m/s², in SDL's axes: x right, y up, z toward the player.
    func padMotion(_ id: UInt8, timestampUs: UInt32, gyro: SIMD3<Float>, accel: SIMD3<Float>)
    /// Fingers 0...65535 across and down, nil when not touching
    func padTouchpad(_ id: UInt8, _ first: SIMD2<UInt16>?, _ second: SIMD2<UInt16>?)
    func padBattery(_ id: UInt8, percent: UInt8, charging: Bool)
    func padDisconnected(_ id: UInt8)
    func takeRumble() -> [ControllerRumble]
    func takeLights() -> [ControllerLight]
}

/// Plays rumble on one controller. The host renews a command while a game keeps the motors
/// running, so after any haptics failure the next command simply starts over.
@MainActor
final class ControllerMotors {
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

    func play(_ rumble: ControllerRumble) {
        let stopping = rumble.low == 0 && rumble.high == 0
        let (low, high, duration) = (Float(rumble.low) / 65535, Float(rumble.high) / 65535, Double(rumble.durationMs) / 1000)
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
                try strong?.set(low, for: duration)
                try weakMotor.set(high, for: duration)
            } else {
                try strong?.set(max(low, high), for: duration)
            }
        } catch { stop() }
    }

    func stop() {
        strong = nil
        weakMotor = nil
    }
}

/// Apple's axes to SDL's, as SDL itself converts them: gyro (x, z, -y), acceleration -(x, y, z) in g.
func controllerMotion(rate: GCRotationRate, acceleration: GCAcceleration) -> (gyro: SIMD3<Float>, accel: SIMD3<Float>) {
    let g: Float = 9.80665
    return (SIMD3(Float(rate.x), Float(rate.z), -Float(rate.y)),
            SIMD3(-Float(acceleration.x) * g, -Float(acceleration.y) * g, -Float(acceleration.z) * g))
}

/// A touchpad finger from Apple's -1...1 (y up) to 0...65535 (y down); nil at the centre, where
/// Apple reports a lifted finger.
func controllerFinger(_ pad: GCControllerDirectionPad) -> SIMD2<UInt16>? {
    let (x, y) = (pad.xAxis.value, pad.yAxis.value)
    guard x != 0 || y != 0, x.isFinite, y.isFinite else { return nil }
    func scale(_ v: Float) -> UInt16 { UInt16(max(0, min(1, v)) * 65535) }
    return SIMD2(scale((1 + x) / 2), scale((1 - y) / 2))
}

/// Forwards the Mac's controllers while armed: up to four, numbered as they arrive. A DualSense
/// becomes one on the host when it can present one (GAME-4), with its motion, touchpad and
/// battery, and shows the light bar the host's game sets.
@MainActor
final class ControllerInput {
    private struct Attachment {
        let id: UInt8
        let token: UUID
        let controller: GCController
        let pad: GCExtendedGamepad
        let kind: ControllerKind
        var waitForNeutral: Bool
        var last: ControllerState?
        var fingers: [SIMD2<UInt16>?] = [nil, nil]
        var battery: (UInt8, Bool)?
        let motors: ControllerMotors
    }

    private weak var peer: ControllerPeer?
    private var attachments: [ObjectIdentifier: Attachment] = [:]
    private var observers: [NSObjectProtocol] = []
    private var feedback: Task<Void, Never>?
    private let started = ProcessInfo.processInfo.systemUptime

    var active: Bool { !observers.isEmpty }

    func start(_ peer: ControllerPeer) {
        guard observers.isEmpty else { return }
        self.peer = peer
        let center = NotificationCenter.default
        observers = [
            center.addObserver(forName: .GCControllerDidConnect, object: nil, queue: .main) { [weak self] notice in
                MainActor.assumeIsolated { if let c = notice.object as? GCController { self?.attach(c) } }
            },
            center.addObserver(forName: .GCControllerDidDisconnect, object: nil, queue: .main) { [weak self] notice in
                MainActor.assumeIsolated { if let c = notice.object as? GCController { self?.detach(c) } }
            }
        ]
        GCController.controllers().forEach(attach)
        feedback = Task { [weak self] in
            var tick = 0
            while !Task.isCancelled {
                self?.exchange(batteries: tick % 100 == 0)
                tick += 1
                try? await Task.sleep(nanoseconds: 15_000_000)
            }
        }
    }

    func stop() {
        observers.forEach(NotificationCenter.default.removeObserver)
        observers.removeAll()
        feedback?.cancel()
        feedback = nil
        for attachment in attachments.values {
            unhook(attachment)
            if attachment.last != nil { peer?.padDisconnected(attachment.id) }
        }
        attachments.removeAll()
        peer = nil
    }

    private func unhook(_ attachment: Attachment) {
        attachment.pad.valueChangedHandler = nil
        attachment.controller.motion?.valueChangedHandler = nil
        if attachment.controller.motion?.sensorsRequireManualActivation == true { attachment.controller.motion?.sensorsActive = false }
        attachment.motors.stop()
    }

    private func attach(_ controller: GCController) {
        let key = ObjectIdentifier(controller)
        guard let peer, attachments[key] == nil, let pad = controller.extendedGamepad,
              let id = (UInt8(0)..<UInt8(4)).first(where: { id in !attachments.values.contains { $0.id == id } }) else { return }
        let kind: ControllerKind = pad is GCDualSenseGamepad && peer.presentsDualSense
            ? (controller.productCategory.contains("Edge") ? .dualSenseEdge : .dualSense) : .xbox
        let token = UUID()
        controller.handlerQueue = .main
        let state = ControllerState.read(pad)
        var attachment = Attachment(id: id, token: token, controller: controller, pad: pad, kind: kind,
                                    waitForNeutral: !state.neutral, motors: .init(controller))
        if kind != .xbox && state.neutral {
            // The host makes its DualSense now, so motion has somewhere to go before a press.
            attachment.last = state
            peer.padState(kind, id, state)
        }
        attachments[key] = attachment
        pad.valueChangedHandler = { [weak self] pad, _ in
            MainActor.assumeIsolated { self?.changed(pad, key: key, token: token) }
        }
        if kind != .xbox, let motion = controller.motion {
            if motion.sensorsRequireManualActivation { motion.sensorsActive = true }
            motion.valueChangedHandler = { [weak self] motion in
                MainActor.assumeIsolated { self?.moved(motion, key: key, token: token) }
            }
        }
    }

    private func detach(_ controller: GCController) {
        guard let attachment = attachments.removeValue(forKey: ObjectIdentifier(controller)) else { return }
        unhook(attachment)
        if attachment.last != nil { peer?.padDisconnected(attachment.id) }
    }

    private func changed(_ pad: GCExtendedGamepad, key: ObjectIdentifier, token: UUID) {
        guard var attachment = attachments[key], attachment.token == token, let peer else { return }
        let state = ControllerState.read(pad)
        if attachment.waitForNeutral {
            if state.neutral { attachment.waitForNeutral = false; attachments[key] = attachment }
            return
        }
        if attachment.last != state && !(attachment.last == nil && state.neutral) {
            attachment.last = state
            peer.padState(attachment.kind, attachment.id, state)
        }
        if attachment.kind != .xbox, let dualSense = pad as? GCDualSenseGamepad {
            let fingers = [controllerFinger(dualSense.touchpadPrimary), controllerFinger(dualSense.touchpadSecondary)]
            if fingers != attachment.fingers {
                attachment.fingers = fingers
                peer.padTouchpad(attachment.id, fingers[0], fingers[1])
            }
        }
        attachments[key] = attachment
    }

    private func moved(_ motion: GCMotion, key: ObjectIdentifier, token: UUID) {
        guard let attachment = attachments[key], attachment.token == token, attachment.last != nil, let peer else { return }
        let (gyro, accel) = controllerMotion(rate: motion.rotationRate, acceleration: motion.acceleration)
        let micros = UInt64(max(0, ProcessInfo.processInfo.systemUptime - started) * 1_000_000)
        peer.padMotion(attachment.id, timestampUs: UInt32(truncatingIfNeeded: micros), gyro: gyro, accel: accel)
    }

    /// Rumble and light bars from the host, and now and then each DualSense's charge.
    private func exchange(batteries: Bool) {
        guard let peer, !attachments.isEmpty else { return }
        for command in peer.takeRumble() {
            attachments.values.first { $0.id == command.id }?.motors.play(command)
        }
        for light in peer.takeLights() {
            guard let controller = attachments.values.first(where: { $0.id == light.id })?.controller else { continue }
            controller.light?.color = GCColor(red: Float(light.red) / 255, green: Float(light.green) / 255, blue: Float(light.blue) / 255)
            controller.playerIndex = light.playerIndex
        }
        guard batteries else { return }
        for (key, var attachment) in attachments where attachment.kind != .xbox && attachment.last != nil {
            guard let battery = attachment.controller.battery else { continue }
            let level = (UInt8(max(0, min(1, battery.batteryLevel)) * 100), battery.batteryState == .charging)
            if attachment.battery.map({ $0 != level }) ?? true {
                attachment.battery = level
                attachments[key] = attachment
                peer.padBattery(attachment.id, percent: level.0, charging: level.1)
            }
        }
    }
}
