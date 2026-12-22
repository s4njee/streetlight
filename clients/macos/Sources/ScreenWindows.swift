import AppKit
import Combine

/// A window on each of this Mac's other screens, full screen and showing that screen's part of a
/// stream of all of them (DESK-7). The viewer's own window shows the first screen's.
@MainActor
final class ScreenWindows {
    private var windows: [NSWindow] = []
    private var views: [StreamNSView] = []
    private weak var media: DesktopMedia?
    private var watches: [AnyCancellable] = []
    private var closing: [NSObjectProtocol] = []

    /// `onClose`: someone closed one of the windows.
    init(_ spread: ScreenSpread, model: ViewerModel, media: DesktopMedia, info: StreamInfo, onClose: @escaping () -> Void) {
        self.media = media
        for (index, (screen, tile)) in zip(spread.screens, spread.tiles).enumerated().dropFirst() {
            let view = StreamNSView(input: model.input)
            view.setVideo(media, width: info.width, height: info.height, output: media.addOutput())
            view.tile = tile
            view.pointerSource = model.pointerSource
            view.control = model.control
            view.onFocus = { [weak model] in model?.focused = $0 }
            let window = NSWindow(contentRect: screen.visibleFrame, styleMask: [.titled, .closable, .miniaturizable, .resizable],
                                  backing: .buffered, defer: false, screen: screen)
            window.title = "\(model.hostName ?? "Streetlight") · screen \(index + 1)"
            window.isReleasedWhenClosed = false
            window.collectionBehavior.insert(.fullScreenPrimary)
            window.backgroundColor = .black
            window.contentView = view
            window.orderFront(nil)
            view.fillScreen = screen
            closing.append(NotificationCenter.default.addObserver(forName: NSWindow.willCloseNotification, object: window, queue: .main) { _ in
                MainActor.assumeIsolated { onClose() }
            })
            windows.append(window)
            views.append(view)
        }
        watches.append(model.$control.sink { [weak self] control in self?.views.forEach { $0.control = control } })
    }

    /// Closes the windows and stops feeding them.
    func close() {
        for observer in closing { NotificationCenter.default.removeObserver(observer) }
        closing.removeAll()
        watches.removeAll()
        media?.removeOutputs()
        for view in views { view.disarm() }
        for window in windows { window.close() }
        windows.removeAll()
        views.removeAll()
    }
}
