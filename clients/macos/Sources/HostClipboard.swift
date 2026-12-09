import AppKit
import StreetlightHost

enum HostClipboardResult {
    static let maxBytes = 64 * 1024
    case unavailable, written, read(Data), empty, denied, invalid

    /// Operate on exact plain text without coercing images, files, or URLs.
    static func exchange(_ outbound: String?, pasteboard: NSPasteboard) -> Self {
        if let string = outbound {
            guard valid(string) else { return .invalid }
            let item = NSPasteboardItem()
            guard item.setString(string, forType: .string) else { return .unavailable }
            pasteboard.clearContents()
            return pasteboard.writeObjects([item]) ? .written : .unavailable
        }
        guard let items = pasteboard.pasteboardItems, items.count == 1,
              let string = items[0].string(forType: .string) else { return .empty }
        return valid(string) ? .read(Data(string.utf8)) : .invalid
    }

    private static func valid(_ string: String) -> Bool {
        string.utf8.count <= maxBytes && !string.utf8.contains(0)
    }
}

// Keep the C buffers on the blocking Rust worker. A delayed main-thread task
// holds only its own data and skips access if its deadline already passed.
private final class ClipboardWork: @unchecked Sendable {
    private let lock = NSLock()
    private let done = DispatchSemaphore(value: 0)
    private var abandoned = false
    private var result: HostClipboardResult = .unavailable

    func execute(_ job: () -> HostClipboardResult) {
        guard lock.withLock({ !abandoned }) else { return }
        let reply = job()
        lock.withLock { if !abandoned { result = reply } }
        done.signal()
    }

    func wait() -> HostClipboardResult {
        if done.wait(timeout: .now() + .seconds(2)) == .timedOut {
            lock.withLock { abandoned = true }
            return .unavailable
        }
        return lock.withLock { result }
    }
}

let receiveHostClipboard: sl_host_clipboard_cb = { ctx, epoch, writing, buffer, capacity, length in
    guard let ctx, let buffer, let length, capacity >= 0 && capacity <= HostClipboardResult.maxBytes else { return 5 }
    let text: String?
    if writing {
        guard length.pointee >= 0 && length.pointee <= capacity,
              let value = String(bytes: UnsafeBufferPointer(start: buffer, count: length.pointee), encoding: .utf8)
        else { return 5 }
        text = value
    } else { text = nil }
    let bridge = Unmanaged<MacHostBridge>.fromOpaque(ctx).takeUnretainedValue()
    let work = ClipboardWork()
    DispatchQueue.main.async { [weak bridge] in
        work.execute { bridge?.exchangeClipboard(epoch: epoch, outbound: text) ?? .unavailable }
    }
    switch work.wait() {
    case .unavailable: return 0
    case .written: return 1
    case .read(let bytes):
        guard bytes.count <= capacity else { return 5 }
        bytes.copyBytes(to: buffer, count: bytes.count)
        length.pointee = bytes.count
        return 2
    case .empty: return 3
    case .denied: return 4
    case .invalid: return 5
    }
}
