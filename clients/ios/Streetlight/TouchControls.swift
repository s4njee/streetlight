import CoreMotion
import StreetlightCore
import SwiftUI
import UIKit

/// Where a game has its on-screen controls (GAME-6), as the core keeps it.
struct TouchLayout: Codable, Equatable {
    struct Place: Codable, Equatable {
        /// The core's name for a control
        let control: String
        /// Points from the left and top edges, or when negative from the right and bottom ones
        var x, y: Float
        var size: Float = 1
    }

    enum Gyro: String, Codable, CaseIterable, Identifiable {
        case off, aiming, always
        var id: Self { self }
        var label: String {
            switch self {
            case .off: "Off"
            case .aiming: "While the left trigger is held"
            case .always: "Always"
            }
        }
    }

    var controls: [Place] = []
    var gyro = Gyro.off
    var gyro_speed: Float = 1

    var json: String { (try? JSONEncoder().encode(self)).map { String(decoding: $0, as: UTF8.self) } ?? "{}" }

    static func parse(_ json: String?) -> TouchLayout? { json.flatMap { try? JSONDecoder().decode(TouchLayout.self, from: Data($0.utf8)) } }

    static let all: [(control: String, mark: String, name: String)] = [
        ("left_stick", "", "Left stick"), ("right_stick", "", "Right stick"), ("dpad", "✛", "Arrows"),
        ("a", "A", "A"), ("b", "B", "B"), ("x", "X", "X"), ("y", "Y", "Y"),
        ("lb", "LB", "Left button"), ("rb", "RB", "Right button"), ("lt", "LT", "Left trigger"), ("rt", "RT", "Right trigger"),
        ("ls", "L3", "Left stick press"), ("rs", "R3", "Right stick press"),
        ("back", "⧉", "Back"), ("start", "☰", "Start"), ("guide", "⌂", "Guide"),
    ]
}

/// The core's on-screen controller: what the fingers on a layout mean.
@MainActor
final class TouchPad {
    private let handle: OpaquePointer?

    init(_ layout: TouchLayout) { handle = sl_touch_new(layout.json) }
    deinit { sl_touch_free(handle) }

    func resize(_ size: CGSize) { sl_touch_resize(handle, Float(size.width), Float(size.height)) }
    func hit(_ p: CGPoint) -> Bool { sl_touch_hit(handle, Float(p.x), Float(p.y)) }
    @discardableResult func finger(_ id: UInt64, _ phase: UInt8, _ p: CGPoint) -> Bool { sl_touch_finger(handle, id, phase, Float(p.x), Float(p.y)) }
    func turned(_ rate: CMRotationRate, turns: UInt8) { sl_touch_turned(handle, Float(rate.x), Float(rate.y), Float(rate.z), turns) }
    func clear() { sl_touch_clear(handle) }

    func spot(_ index: Int) -> (middle: CGPoint, radius: CGFloat)? {
        var out: [Float] = [0, 0, 0]
        guard sl_touch_spot(handle, index, &out) else { return nil }
        return (CGPoint(x: CGFloat(out[0]), y: CGFloat(out[1])), CGFloat(out[2]))
    }

    var state: ViewerGamepadState {
        let s = sl_touch_state(handle)
        return .init(buttons: s.buttons, lx: s.lx, ly: s.ly, rx: s.rx, ry: s.ry, lt: s.lt, rt: s.rt)
    }
}

/// Draws the controls over the picture. Touches beside them go to what is underneath.
final class TouchControlsView: UIView {
    var emit: ((ViewerGamepadState) -> Void)?
    /// While editing: a control was picked, or moved to a new place
    var picked: ((String?) -> Void)?
    var moved: ((TouchLayout) -> Void)?

    private(set) var layout = TouchLayout()
    private var pad = TouchPad(TouchLayout())
    private var editing = false
    private var selected: String?
    private var sent: ViewerGamepadState?
    private var fingers: [ObjectIdentifier: UInt64] = [:]
    private var nextFinger: UInt64 = 0
    private var dragged: (index: Int, offset: CGSize)?
    private let motion = CMMotionManager()
    private let tap = UIImpactFeedbackGenerator(style: .light)

    override init(frame: CGRect) {
        super.init(frame: frame)
        isMultipleTouchEnabled = true
        isOpaque = false
        backgroundColor = .clear
        contentMode = .redraw
        isAccessibilityElement = true
        accessibilityLabel = "On-screen controller"
        accessibilityIdentifier = "touchControls"
    }

    required init?(coder: NSCoder) { nil }

    func show(_ layout: TouchLayout, editing: Bool, selected: String?) {
        if self.layout != layout || self.editing != editing {
            if self.editing != editing { release() }
            self.layout = layout
            self.editing = editing
            pad = TouchPad(layout)
            pad.resize(bounds.size)
            fingers.removeAll()
            send()
        }
        self.selected = selected
        setNeedsDisplay()
        followMotion()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        pad.resize(bounds.size)
        setNeedsDisplay()
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window == nil { release() }
        followMotion()
    }

    /// Lets go of everything.
    func release() {
        fingers.removeAll()
        dragged = nil
        pad.clear()
        send()
    }

    private func followMotion() {
        guard window != nil, !editing, layout.gyro != .off, motion.isDeviceMotionAvailable else { return motion.stopDeviceMotionUpdates() }
        guard !motion.isDeviceMotionActive else { return }
        motion.deviceMotionUpdateInterval = 1 / 100
        motion.startDeviceMotionUpdates(to: .main) { [weak self] now, _ in
            MainActor.assumeIsolated {
                guard let self, let now, self.motion.isDeviceMotionActive else { return }
                self.pad.turned(now.rotationRate, turns: Self.turns(self.window?.windowScene?.interfaceOrientation))
                self.send()
            }
        }
    }

    /// How many quarters to the left the device is held from upright.
    static func turns(_ orientation: UIInterfaceOrientation?) -> UInt8 {
        switch orientation { case .landscapeRight: 1; case .portraitUpsideDown: 2; case .landscapeLeft: 3; default: 0 }
    }

    private func send() {
        let state = editing ? ViewerGamepadState(buttons: 0, lx: 0, ly: 0, rx: 0, ry: 0, lt: 0, rt: 0) : pad.state
        if state == sent || (sent == nil && state.neutral) { return }
        sent = state
        emit?(state)
    }

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool { editing || pad.hit(point) }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            let point = touch.location(in: self)
            if editing {
                guard dragged == nil else { continue }
                let near = layout.controls.indices.compactMap { index in pad.spot(index).map { (index, $0) } }
                    .filter { hypot(point.x - $0.1.middle.x, point.y - $0.1.middle.y) <= $0.1.radius * 1.2 }
                    .min { hypot(point.x - $0.1.middle.x, point.y - $0.1.middle.y) < hypot(point.x - $1.1.middle.x, point.y - $1.1.middle.y) }
                dragged = near.map { ($0.0, CGSize(width: $0.1.middle.x - point.x, height: $0.1.middle.y - point.y)) }
                picked?(near.map { layout.controls[$0.0].control })
            } else {
                nextFinger += 1
                guard pad.finger(nextFinger, 0, point) else { continue }
                fingers[ObjectIdentifier(touch)] = nextFinger
                tap.impactOccurred()
            }
        }
        changed()
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            let point = touch.location(in: self)
            if let dragged, editing {
                drag(dragged.index, to: CGPoint(x: point.x + dragged.offset.width, y: point.y + dragged.offset.height))
            } else if let finger = fingers[ObjectIdentifier(touch)] {
                pad.finger(finger, 1, point)
            }
        }
        changed()
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        if editing, dragged != nil { dragged = nil; moved?(layout) }
        for touch in touches {
            if let finger = fingers.removeValue(forKey: ObjectIdentifier(touch)) { pad.finger(finger, 2, .zero) }
        }
        changed()
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) { touchesEnded(touches, with: event) }

    /// Puts a control's middle at a point, measured from the edges it's nearest.
    func drag(_ index: Int, to point: CGPoint) {
        guard let radius = pad.spot(index)?.radius else { return }
        let x = min(max(point.x, radius), bounds.width - radius), y = min(max(point.y, radius), bounds.height - radius)
        layout.controls[index].x = Float(x < bounds.midX ? x : x - bounds.width)
        layout.controls[index].y = Float(y < bounds.midY ? y : y - bounds.height)
        pad = TouchPad(layout)
        pad.resize(bounds.size)
    }

    private func changed() { send(); setNeedsDisplay() }

    override func draw(_ rect: CGRect) {
        guard let context = UIGraphicsGetCurrentContext() else { return }
        let state = pad.state
        let bits = ["a": 0, "b": 1, "x": 2, "y": 3, "lb": 4, "rb": 5, "back": 6, "start": 7, "guide": 8, "ls": 9, "rs": 10]
        for (index, place) in layout.controls.enumerated() {
            guard let (middle, radius) = pad.spot(index) else { continue }
            let held = switch place.control {
            case "lt": state.lt > 0
            case "rt": state.rt > 0
            case "dpad": state.buttons >> 11 & 15 != 0
            default: bits[place.control].map { state.buttons >> $0 & 1 != 0 } ?? false
            }
            let circle = CGRect(x: middle.x - radius, y: middle.y - radius, width: radius * 2, height: radius * 2).insetBy(dx: 1, dy: 1)
            context.setFillColor(UIColor(white: held ? 1 : 0, alpha: held ? 0.45 : 0.3).cgColor)
            context.fillEllipse(in: circle)
            context.setStrokeColor((editing && selected == place.control ? UIColor.systemOrange : UIColor(white: 1, alpha: 0.6)).cgColor)
            context.setLineWidth(editing && selected == place.control ? 3 : 1.5)
            context.strokeEllipse(in: circle)
            if place.control.hasSuffix("_stick") {
                let (x, y) = place.control == "left_stick" ? (state.lx, state.ly) : (state.rx, state.ry)
                let reach = radius * 0.5
                let knob = CGPoint(x: middle.x + CGFloat(x) / 32767 * reach, y: middle.y - CGFloat(y) / 32767 * reach)
                context.setFillColor(UIColor(white: 1, alpha: 0.5).cgColor)
                context.fillEllipse(in: CGRect(x: knob.x - radius * 0.4, y: knob.y - radius * 0.4, width: radius * 0.8, height: radius * 0.8))
            } else if let mark = TouchLayout.all.first(where: { $0.control == place.control })?.mark {
                let size = radius * (place.control == "dpad" ? 1.3 : mark.count > 1 ? 0.62 : 0.85)
                let text = NSAttributedString(string: mark, attributes: [.font: UIFont.systemFont(ofSize: size, weight: .semibold),
                                                                        .foregroundColor: UIColor(white: 1, alpha: 0.9)])
                let bounds = text.size()
                text.draw(at: CGPoint(x: middle.x - bounds.width / 2, y: middle.y - bounds.height / 2))
            }
        }
    }
}

/// The on-screen controller over the picture, and while editing the bar that changes it.
struct TouchControls: View {
    @ObservedObject var model: ViewerModel
    @State private var selected: String?

    private struct Surface: UIViewRepresentable {
        let layout: TouchLayout
        let editing: Bool
        @Binding var selected: String?
        let emit: (ViewerGamepadState) -> Void
        let moved: (TouchLayout) -> Void

        func makeUIView(context: Context) -> TouchControlsView { TouchControlsView() }

        func updateUIView(_ view: TouchControlsView, context: Context) {
            view.emit = emit
            view.moved = moved
            view.picked = { selected = $0 }
            view.show(layout, editing: editing, selected: selected)
        }

        static func dismantleUIView(_ view: TouchControlsView, coordinator: ()) { view.release() }
    }

    var body: some View {
        Surface(layout: model.touchLayout, editing: model.touchEditing, selected: $selected,
                emit: { model.touched($0) }, moved: { model.touchLayout = $0 })
            .overlay(alignment: .center) { if model.touchEditing { bar } }
    }

    private var bar: some View {
        VStack(spacing: 10) {
            Text(selected.flatMap(name) ?? "Drag a control to move it").font(.headline)
            HStack(spacing: 12) {
                Button("Smaller", systemImage: "minus") { resize(by: 1 / 1.15) }.accessibilityIdentifier("touchSmaller")
                Button("Larger", systemImage: "plus") { resize(by: 1.15) }.accessibilityIdentifier("touchLarger")
                Button("Hide", systemImage: "eye.slash") {
                    model.touchLayout.controls.removeAll { $0.control == selected }
                    selected = nil
                }
            }
            .labelStyle(.iconOnly).buttonStyle(.bordered).disabled(selected == nil)
            HStack(spacing: 12) {
                Menu("Show") {
                    ForEach(TouchLayout.all.filter { item in !model.touchLayout.controls.contains { $0.control == item.control } }, id: \.control) { item in
                        Button(item.name) {
                            model.touchLayout.controls.append(.init(control: item.control, x: 200, y: 200))
                            selected = item.control
                        }
                    }
                }
                Menu("Gyro aiming") {
                    Picker("Gyro aiming", selection: $model.touchLayout.gyro) { ForEach(TouchLayout.Gyro.allCases) { Text($0.label).tag($0) } }
                    Picker("Speed", selection: $model.touchLayout.gyro_speed) {
                        ForEach([Float(0.5), 1, 1.5, 2, 3], id: \.self) { Text("Speed \($0.formatted())×").tag($0) }
                    }
                }
                Button("Reset") { model.resetTouchLayout(); selected = nil }
            }
            HStack(spacing: 12) {
                Button("Cancel", role: .cancel) { model.editTouch(false, save: false) }
                Button("Save") { model.editTouch(false, save: true) }.buttonStyle(.borderedProminent).accessibilityIdentifier("saveTouchLayout")
            }
            if let problem = model.touchProblem { Text(problem).font(.footnote).foregroundStyle(.red) }
        }
        .padding(14)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
        .fixedSize()
    }

    private func name(_ control: String) -> String? { TouchLayout.all.first { $0.control == control }?.name }

    private func resize(by factor: Float) {
        guard let index = model.touchLayout.controls.firstIndex(where: { $0.control == selected }) else { return }
        model.touchLayout.controls[index].size = min(2.5, max(0.5, model.touchLayout.controls[index].size * factor))
    }
}
