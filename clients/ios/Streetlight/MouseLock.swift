import GameController
import ObjectiveC
import UIKit

/// Takes an iPad's mouse or trackpad for a game (GAME-7). iPadOS hides and holds its pointer when
/// the window's controller asks, for an app that fills the screen, and motion then comes from Game
/// Controller. The tests use a stand-in.
@MainActor
protocol MouseLocking: AnyObject {
    /// Motion in points, right and down
    var moved: ((CGFloat, CGFloat) -> Void)? { get set }
    var button: ((UInt8, Bool) -> Void)? { get set }
    var scrolled: ((CGFloat, CGFloat) -> Void)? { get set }
    var held: Bool { get }
    func take(in window: UIWindow)
    func letGo()
}

@MainActor
final class MouseLock: MouseLocking {
    var moved: ((CGFloat, CGFloat) -> Void)?
    var button: ((UInt8, Bool) -> Void)?
    var scrolled: ((CGFloat, CGFloat) -> Void)?
    private weak var controller: UIViewController?
    private var mice: [GCMouse] = []
    private var arrival: NSObjectProtocol?

    /// Whether iPadOS holds the pointer. It says no beside another app, and on an iPhone.
    var held: Bool { controller?.view.window?.windowScene?.pointerLockState?.isLocked == true }

    func take(in window: UIWindow) {
        guard controller == nil, let root = window.rootViewController else { return }
        controller = root
        PointerLockRequest.ask(true, of: root)
        GCMouse.mice().forEach(listen)
        arrival = NotificationCenter.default.addObserver(forName: .GCMouseDidConnect, object: nil, queue: .main) { [weak self] note in
            guard let mouse = note.object as? GCMouse else { return }
            MainActor.assumeIsolated { self?.listen(to: mouse) }
        }
    }

    func letGo() {
        guard let controller else { return }
        PointerLockRequest.ask(false, of: controller)
        self.controller = nil
        if let arrival { NotificationCenter.default.removeObserver(arrival) }
        arrival = nil
        for input in mice.compactMap(\.mouseInput) {
            input.mouseMovedHandler = nil
            input.scroll.valueChangedHandler = nil
            for key in [input.leftButton, input.rightButton, input.middleButton].compactMap({ $0 }) + (input.auxiliaryButtons ?? []) {
                key.pressedChangedHandler = nil
            }
        }
        mice = []
    }

    private func listen(to mouse: GCMouse) {
        guard let input = mouse.mouseInput else { return }
        mice.append(mouse)
        mouse.handlerQueue = .main
        input.mouseMovedHandler = { [weak self] _, x, y in
            MainActor.assumeIsolated { if let self, self.held { self.moved?(CGFloat(x), CGFloat(-y)) } }
        }
        input.scroll.valueChangedHandler = { [weak self] _, x, y in
            MainActor.assumeIsolated { if let self, self.held { self.scrolled?(CGFloat(x), CGFloat(y)) } }
        }
        // Left, right, middle, back and forward, as sl_input_mouse_button counts them
        let keys = [input.leftButton, input.rightButton, input.middleButton].enumerated().map { ($0.offset, $0.element) }
            + (input.auxiliaryButtons ?? []).prefix(2).enumerated().map { ($0.offset + 3, Optional($0.element)) }
        for (number, key) in keys {
            key?.pressedChangedHandler = { [weak self] _, _, down in
                // A release always goes, so nothing stays held when the pointer comes back.
                MainActor.assumeIsolated { if let self, self.held || !down { self.button?(UInt8(number), down) } }
            }
        }
    }
}

/// SwiftUI's window controller has no way to ask for pointer lock, so its class is given the answer.
@MainActor
private enum PointerLockRequest {
    private static var asked = false
    private static var taught: Set<ObjectIdentifier> = []

    static func ask(_ on: Bool, of controller: UIViewController) {
        asked = on
        let kind: AnyClass = type(of: controller)
        if taught.insert(ObjectIdentifier(kind)).inserted {
            let selector = #selector(getter: UIViewController.prefersPointerLocked)
            let answer: @convention(block) (AnyObject) -> Bool = { _ in MainActor.assumeIsolated { asked } }
            let made = imp_implementationWithBlock(answer)
            if !class_addMethod(kind, selector, made, "B@:"), let own = class_getInstanceMethod(kind, selector) {
                method_setImplementation(own, made)
            }
        }
        controller.setNeedsUpdateOfPrefersPointerLocked()
    }
}
