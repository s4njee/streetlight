import CoreGraphics
import Foundation
import StreetlightCore

/// The host's pointer now, for a stream this device draws it on (`cursor_metadata`).
struct HostPointer: Equatable {
    /// In the source picture's pixels, top-left origin
    var x, y: Int32
    var source: CGSize
    var shapeID: UInt32
    var visible: Bool
    /// A game on the host took the mouse: lock this device's pointer and send relative motion.
    var captured: Bool
}

/// A pointer image from the host, in its premultiplied RGBA pixels.
struct PointerImage {
    let id: UInt32
    let image: CGImage
    let size: CGSize
    /// From the image's top left, in pixels
    let hotspot: CGPoint

    init?(id: UInt32, rgba: Data, width: Int, height: Int, hotspot: CGPoint) {
        guard width > 0, height > 0, rgba.count == width * height * 4, let provider = CGDataProvider(data: rgba as CFData),
              let space = CGColorSpace(name: CGColorSpace.sRGB),
              let image = CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4,
                                  space: space, bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
                                  provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent) else { return nil }
        (self.id, self.image, self.size, self.hotspot) = (id, image, CGSize(width: width, height: height), hotspot)
    }
}

protocol PointerSource: AnyObject {
    func pointer() -> HostPointer?
    func pointerImage(_ id: UInt32) -> PointerImage?
}

extension HostPointer {
    init?(of client: OpaquePointer) {
        var p = SLPointer()
        guard sl_pointer(client, &p) else { return nil }
        self.init(x: p.x, y: p.y, source: CGSize(width: Int(p.source_width), height: Int(p.source_height)),
                  shapeID: p.shape_id, visible: p.visible, captured: p.captured)
    }
}

extension PointerImage {
    init?(_ id: UInt32, of client: OpaquePointer) {
        var width: UInt32 = 0, height: UInt32 = 0, hx: Int32 = 0, hy: Int32 = 0
        var rgba = [UInt8](repeating: 0, count: 256 * 256 * 4)
        let count = rgba.withUnsafeMutableBufferPointer {
            sl_pointer_image(client, id, &width, &height, &hx, &hy, $0.baseAddress, $0.count)
        }
        guard count > 0 else { return nil }
        self.init(id: id, rgba: Data(rgba[..<count]), width: Int(width), height: Int(height), hotspot: CGPoint(x: Int(hx), y: Int(hy)))
    }
}
