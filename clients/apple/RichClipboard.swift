import Foundation
import StreetlightCore
import UniformTypeIdentifiers
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// One copy on a clipboard, as the host's rich clipboard carries it (DESK-3): plain text, a
/// picture as PNG, or formatted text as HTML with its plain text.
enum ClipContent: Equatable, Sendable {
    case text(String)
    case picture(Data)
    case formatted(html: String, plain: String?)

    /// What a message calls it.
    var kind: String {
        switch self {
        case .text: "text"
        case .picture: "picture"
        case .formatted: "formatted text"
        }
    }

    /// The host's clipboard for the stream with `epoch`: nil when it has nothing to copy.
    static func read(_ handle: OpaquePointer, epoch: UInt64) throws -> ClipContent? {
        var out = SLClipboardContent()
        var error: UnsafeMutablePointer<CChar>?
        guard sl_clipboard_read_rich(handle, epoch, &out, &error) else {
            throw ClipboardFailure(taking: error, or: "Could not copy the host's clipboard.")
        }
        defer { sl_clipboard_content_free(&out) }
        let data = out.len == 0 || out.data == nil ? Data() : Data(bytes: out.data, count: out.len)
        let plain = out.plain_text.map { String(cString: $0) }
        return switch out.kind {
        case 1: .text(String(decoding: data, as: UTF8.self))
        case 2: .picture(data)
        case 3: .formatted(html: String(decoding: data, as: UTF8.self), plain: plain)
        default: nil
        }
    }

    /// Puts this on the host's clipboard, for the stream with `epoch`. Formatted text too large
    /// to send goes as its plain text.
    func send(_ handle: OpaquePointer, epoch: UInt64) throws {
        let (kind, data, plain): (UInt8, Data, String?) = switch self {
        case .text(let text): (1, Data(text.utf8), nil)
        case .picture(let png): (2, png, nil)
        case .formatted(let html, let plain): (3, Data(html.utf8), plain)
        }
        var error: UnsafeMutablePointer<CChar>?
        let sent = data.withUnsafeBytes { bytes in
            let base = bytes.bindMemory(to: UInt8.self).baseAddress
            return if let plain {
                plain.withCString { sl_clipboard_write_rich(handle, epoch, kind, base, bytes.count, $0, &error) }
            } else {
                sl_clipboard_write_rich(handle, epoch, kind, base, bytes.count, nil, &error)
            }
        }
        guard sent else { throw ClipboardFailure(taking: error, or: "Could not send the clipboard to the host.") }
    }
}

struct ClipboardFailure: LocalizedError {
    let errorDescription: String?

    init(taking error: UnsafeMutablePointer<CChar>?, or fallback: String) {
        errorDescription = error.map { String(cString: $0) } ?? fallback
        sl_string_free(error)
    }
}

#if os(macOS)
extension ClipContent {
    /// The richest thing on `pasteboard`. Formatted text comes as HTML, from RTF if that's all an
    /// app gives, as TextEdit does. A copied file's icon isn't a picture: its name is the text.
    static func local(_ pasteboard: NSPasteboard) -> ClipContent? {
        let types = pasteboard.types ?? []
        let plain = pasteboard.string(forType: .string).flatMap { $0.isEmpty ? nil : $0 }
        let picture = types.contains(.fileURL) ? nil
            : pasteboard.data(forType: .png) ?? pasteboard.data(forType: .tiff).flatMap(png(from:))
        if let html = pasteboard.string(forType: .html), plain != nil || picture == nil {
            return .formatted(html: html, plain: plain)
        }
        if picture == nil, plain != nil, let rtf = pasteboard.data(forType: .rtf), let html = html(fromRTF: rtf) {
            return .formatted(html: html, plain: plain)
        }
        if let picture { return .picture(picture) }
        return plain.map(ClipContent.text)
    }

    /// Puts it on `pasteboard` in each form Mac apps paste: formatted text as HTML, RTF and plain
    /// text, and a picture as PNG and TIFF. On the main thread: HTML becomes RTF through WebKit.
    @MainActor func put(on pasteboard: NSPasteboard) {
        switch self {
        case .text(let text):
            pasteboard.declareTypes([.string], owner: nil)
            pasteboard.setString(text, forType: .string)
        case .picture(let png):
            let tiff = NSBitmapImageRep(data: png)?.tiffRepresentation
            pasteboard.declareTypes(tiff == nil ? [.png] : [.png, .tiff], owner: nil)
            pasteboard.setData(png, forType: .png)
            if let tiff { pasteboard.setData(tiff, forType: .tiff) }
        case .formatted(let html, let plain):
            let rtf = Self.rtf(fromHTML: html)
            pasteboard.declareTypes([.html] + (rtf == nil ? [] : [.rtf]) + (plain == nil ? [] : [.string]), owner: nil)
            pasteboard.setString(html, forType: .html)
            if let rtf { pasteboard.setData(rtf, forType: .rtf) }
            if let plain { pasteboard.setString(plain, forType: .string) }
        }
    }

    private static func png(from image: Data) -> Data? {
        NSBitmapImageRep(data: image)?.representation(using: .png, properties: [:])
    }

    private static func html(fromRTF rtf: Data) -> String? {
        guard let text = NSAttributedString(rtf: rtf, documentAttributes: nil),
              let html = try? text.data(from: NSRange(location: 0, length: text.length),
                                        documentAttributes: [.documentType: NSAttributedString.DocumentType.html])
        else { return nil }
        return String(decoding: html, as: UTF8.self)
    }

    @MainActor private static func rtf(fromHTML html: String) -> Data? {
        guard let text = try? NSAttributedString(data: Data(html.utf8), options: [
            .documentType: NSAttributedString.DocumentType.html,
            .characterEncoding: String.Encoding.utf8.rawValue,
        ], documentAttributes: nil) else { return nil }
        return try? text.data(from: NSRange(location: 0, length: text.length),
                              documentAttributes: [.documentType: NSAttributedString.DocumentType.rtf])
    }
}
#else
extension ClipContent {
    /// What the system paste button can hand over.
    static let pasteTypes: [UTType] = [.html, .image, .plainText]

    /// Puts it on `pasteboard` as one item, in each form it has.
    func put(on pasteboard: UIPasteboard) {
        switch self {
        case .text(let text):
            pasteboard.string = text
        case .picture(let png):
            pasteboard.setItems([[UTType.png.identifier: png]])
        case .formatted(let html, let plain):
            var item: [String: Any] = [UTType.html.identifier: html]
            if let plain { item[UTType.utf8PlainText.identifier] = plain }
            pasteboard.setItems([item])
        }
    }

    /// The richest form of the first item the paste button handed over: formatted text with its
    /// plain text, a picture as PNG, or plain text.
    static func pasted(_ providers: [NSItemProvider]) async -> ClipContent? {
        guard let item = providers.first else { return nil }
        let has = { (type: UTType) in item.hasItemConformingToTypeIdentifier(type.identifier) }
        let plain = has(.plainText) ? await text(item) : nil
        if has(.html), plain != nil || !has(.image),
           let html = await data(item, .html).map({ String(decoding: $0, as: UTF8.self) }) {
            return .formatted(html: html, plain: plain)
        }
        if has(.png), let png = await data(item, .png) { return .picture(png) }
        if has(.image), let image = await data(item, .image), let png = UIImage(data: image)?.pngData() {
            return .picture(png)
        }
        return plain.map(ClipContent.text)
    }

    private static func data(_ item: NSItemProvider, _ type: UTType) async -> Data? {
        await withCheckedContinuation { done in
            _ = item.loadDataRepresentation(forTypeIdentifier: type.identifier) { data, _ in done.resume(returning: data) }
        }
    }

    private static func text(_ item: NSItemProvider) async -> String? {
        await withCheckedContinuation { done in
            _ = item.loadObject(ofClass: NSString.self) { text, _ in
                done.resume(returning: (text as? String).flatMap { $0.isEmpty ? nil : $0 })
            }
        }
    }
}
#endif
