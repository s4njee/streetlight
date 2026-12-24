import AppKit

enum Codec: String, CaseIterable, Identifiable, Codable {
    case h264 = "H264"
    case hevc = "Hevc"
    /// Sharp text (DESK-5): H.264 High 4:4:4, full colour detail for text, encoded on the host's CPU
    case sharp = "H264444"

    var id: Self { self }
    var label: String {
        switch self {
        case .h264: "H.264"
        case .hevc: "HEVC"
        case .sharp: "Sharp text"
        }
    }
}

struct StreamInfo: Decodable {
    let width, height, fps: Int
    let codec: Codec
    let audio_channels, audio_sample_rate: Int
    /// The viewer draws the host's pointer (older hosts leave this out)
    let cursor_metadata: Bool?

    var label: String { "\(width) × \(height) · \(fps) Hz · \(codec.label)" }
}

struct StreamRequest: Encodable {
    struct Display: Encodable {
        var width = 1920, height = 1080, fps = 60
        var scale = 1.0
        let virtual_display: Bool
    }

    var display: Display
    let codec: Codec
    let color = "Sdr709"
    var bitrate_kbps = 20_000
    let fec_percent = 20
    let max_shard_bytes = 1_200
    let pace_mbps = UInt32.max // The host paces and repairs as the network needs (VIDEO-2, VIDEO-3).
    var app: String? = nil // An entry from the host's app list; nil is the desktop.
}

/// One screen's part of a stream of all of this Mac's screens (DESK-7): pixels of the frame,
/// from its top left.
struct ScreenTile: Decodable, Equatable {
    let x, y, width, height: Int
}

/// This Mac's screens as monitors for the host to make (DESK-7).
enum ScreenLayout {
    /// The layout of `screens`, each a frame in AppKit's global points (from the main screen's
    /// bottom left, up) and its backing scale, in their order.
    static func layout(_ screens: [(frame: CGRect, scale: CGFloat)], mainHeight: CGFloat) -> MonitorLayout {
        MonitorLayout(monitors: screens.map { screen in
            MonitorLayout.Monitor(x: Int(screen.frame.minX.rounded()), y: Int((mainHeight - screen.frame.maxY).rounded()),
                                  pixel_width: Int((screen.frame.width * screen.scale).rounded()),
                                  pixel_height: Int((screen.frame.height * screen.scale).rounded()),
                                  scale_120: Int((screen.scale * 120).rounded()))
        })
    }

    /// This Mac's screens left to right, with their layout; nil with only one.
    @MainActor static func current() -> (layout: MonitorLayout, screens: [NSScreen])? {
        let screens = NSScreen.screens.sorted { ($0.frame.minX, -$0.frame.maxY) < ($1.frame.minX, -$1.frame.maxY) }
        guard screens.count > 1, let main = NSScreen.screens.first else { return nil }
        return (layout(screens.map { ($0.frame, $0.backingScaleFactor) }, mainHeight: main.frame.height), screens)
    }
}

/// A stream of this Mac's screens: a window on each, showing its tile (DESK-7)
struct ScreenSpread {
    let screens: [NSScreen]
    let tiles: [ScreenTile]
}

struct ViewerError: LocalizedError {
    var errorDescription: String?
    init(_ message: String) { errorDescription = message }
}

struct VideoGeometry {
    /// A view's size in whole, even pixels: the size a monitor that fits it exactly has.
    static func pixels(of size: CGSize, scale: CGFloat) -> (Int, Int) {
        let even = { (points: CGFloat) in max(0, Int((points * scale).rounded())) & ~1 }
        return (even(size.width), even(size.height))
    }

    static func picture(in bounds: CGRect, width: Int, height: Int) -> CGRect? {
        guard width > 0, height > 0, bounds.width > 0, bounds.height > 0 else { return nil }
        let w: CGFloat, h: CGFloat
        if bounds.width * CGFloat(height) <= bounds.height * CGFloat(width) {
            w = bounds.width
            h = bounds.width * CGFloat(height) / CGFloat(width)
        } else {
            w = bounds.height * CGFloat(width) / CGFloat(height)
            h = bounds.height
        }
        return CGRect(x: bounds.midX - w / 2, y: bounds.midY - h / 2, width: w, height: h)
    }

    static func actual(in bounds: CGRect, width: Int, height: Int, backingScale: CGFloat,
                       pan: CGPoint) -> (rect: CGRect, pan: CGPoint)? {
        guard width > 0, height > 0, backingScale > 0, bounds.width > 0, bounds.height > 0 else { return nil }
        let w = CGFloat(width) / backingScale, h = CGFloat(height) / backingScale
        let x = max(0, (w - bounds.width) / 2), y = max(0, (h - bounds.height) / 2)
        let pan = CGPoint(x: min(x, max(-x, pan.x)), y: min(y, max(-y, pan.y)))
        // Snap the content origin so each source pixel covers one backing pixel.
        func snap(_ n: CGFloat) -> CGFloat { (n * backingScale).rounded() / backingScale }
        return (CGRect(x: snap(bounds.midX - w / 2 + pan.x), y: snap(bounds.midY - h / 2 + pan.y),
                       width: w, height: h), pan)
    }

    /// One screen's `tile` of a `width` by `height` frame, fitted to `bounds` (DESK-7): where the
    /// whole frame is drawn so the tile fills as much of `bounds` as it can, and where the tile is.
    static func tiled(in bounds: CGRect, width: Int, height: Int, tile: ScreenTile) -> (picture: CGRect, visible: CGRect)? {
        guard width > 0, height > 0, let visible = picture(in: bounds, width: tile.width, height: tile.height) else { return nil }
        let scale = visible.width / CGFloat(tile.width)
        let picture = CGRect(x: visible.minX - CGFloat(tile.x) * scale,
                             y: visible.maxY + CGFloat(tile.y) * scale - CGFloat(height) * scale,
                             width: CGFloat(width) * scale, height: CGFloat(height) * scale)
        return (picture, visible)
    }

    /// Points, not backing pixels. NSView is unflipped; protocol coordinates are top-down.
    static func pointer(_ p: CGPoint, in r: CGRect, clamp: Bool = false) -> (UInt16, UInt16)? {
        guard r.width > 0, r.height > 0, p.x.isFinite, p.y.isFinite else { return nil }
        let x = (p.x - r.midX) / r.width + 0.5, y = (r.midY - p.y) / r.height + 0.5
        guard clamp || ((0...1).contains(x) && (0...1).contains(y)) else { return nil }
        return (quantize(x), quantize(y))
    }

    /// Where a point of the host's `source` picture is on the view, for drawing its pointer.
    static func viewPoint(x: Int32, y: Int32, source: CGSize, in r: CGRect) -> CGPoint? {
        guard source.width > 0, source.height > 0, r.width > 0, r.height > 0 else { return nil }
        return CGPoint(x: r.minX + CGFloat(x) * r.width / source.width, y: r.maxY - CGFloat(y) * r.height / source.height)
    }

    /// The frame of a pointer image with its hotspot at `at`, scaled like the picture. Image and
    /// hotspot are in the source's pixels, the hotspot from the image's top left.
    static func pointerFrame(at: CGPoint, image: CGSize, hotspot: CGPoint, source: CGSize, in r: CGRect) -> CGRect {
        let sx = r.width / max(1, source.width), sy = r.height / max(1, source.height)
        let top = at.y + hotspot.y * sy
        return CGRect(x: at.x - hotspot.x * sx, y: top - image.height * sy, width: image.width * sx, height: image.height * sy)
    }

    private static func quantize(_ value: CGFloat) -> UInt16 {
        UInt16((min(max(0, value), 1) * 65535).rounded())
    }
}

enum AnnexB {
    static func units(_ bytes: UnsafeBufferPointer<UInt8>) -> [Range<Int>] {
        var ranges: [Range<Int>] = []
        var zeros = 0
        var start: Int?
        for i in bytes.indices {
            if bytes[i] == 0 { zeros += 1; continue }
            if bytes[i] == 1, zeros >= 2 {
                let end = i - zeros
                if let start, start < end { ranges.append(start..<end) }
                start = i + 1
            }
            zeros = 0
        }
        let end = bytes.count - zeros
        if let start, start < end { ranges.append(start..<end) }
        return ranges
    }

    static func type(_ firstByte: UInt8, codec: Codec) -> UInt8 {
        codec == .hevc ? (firstByte >> 1) & 0x3f : firstByte & 0x1f
    }

    static func parameterTypes(_ codec: Codec) -> [UInt8] {
        codec == .hevc ? [32, 33, 34] : [7, 8]
    }

    static func sample(_ bytes: UnsafeBufferPointer<UInt8>, ranges: [Range<Int>], codec: Codec) -> Data {
        var output = Data(capacity: bytes.count)
        let excluded = parameterTypes(codec) + [codec == .hevc ? 35 : 9]
        for range in ranges where !excluded.contains(type(bytes[range.lowerBound], codec: codec)) {
            var length = UInt32(range.count).bigEndian
            withUnsafeBytes(of: &length) { output.append(contentsOf: $0) }
            output.append(contentsOf: bytes[range])
        }
        return output
    }
}

enum DesktopKeys {
    // Physical macOS virtual key codes → Linux evdev. The host layout supplies characters.
    static let evdev: [UInt16: UInt16] = [
        0:30, 1:31, 2:32, 3:33, 4:35, 5:34, 6:44, 7:45, 8:46, 9:47, 10:86, 11:48,
        12:16, 13:17, 14:18, 15:19, 16:21, 17:20, 18:2, 19:3, 20:4, 21:5, 22:7, 23:6,
        24:13, 25:10, 26:8, 27:12, 28:9, 29:11, 30:27, 31:24, 32:22, 33:26, 34:23,
        35:25, 36:28, 37:38, 38:36, 39:40, 40:37, 41:39, 42:43, 43:51, 44:53, 45:49,
        46:50, 47:52, 48:15, 49:57, 50:41, 51:14, 53:1, 54:126, 55:125, 56:42,
        57:58, 58:56, 59:29, 60:54, 61:100, 62:97, 64:183, 65:83, 67:55, 69:78, 71:69,
        75:98, 76:96, 78:74, 79:184, 80:185, 81:117, 82:82, 83:79, 84:80, 85:81,
        86:75, 87:76, 88:77, 89:71, 90:186, 91:72, 92:73, 96:63, 97:64, 98:65,
        99:61, 100:66, 101:67, 103:87, 105:99, 107:70, 109:68, 111:88, 113:119,
        114:110, 115:102, 116:104, 117:111, 118:62, 119:107, 120:60, 121:109, 122:59,
        123:105, 124:106, 125:108, 126:103,
    ]
    static let modifierMask: [UInt16: UInt] = [54:0x10, 55:0x08, 56:0x02, 58:0x20,
                                               59:0x01, 60:0x04, 61:0x40, 62:0x2000]
}

struct DesktopScroll {
    private var x = 0.0, y = 0.0

    mutating func add(x dx: Double, y dy: Double, precise: Bool) -> (Int32, Int32) {
        guard dx.isFinite, dy.isFinite else { return (0, 0) }
        let units = precise ? 8.0 : 120.0
        x += dx * units
        y += dy * units
        let result = (Int32(max(-1200, min(1200, x))), Int32(max(-1200, min(1200, y))))
        x = x.isFinite ? x.truncatingRemainder(dividingBy: 1) : 0
        y = y.isFinite ? y.truncatingRemainder(dividingBy: 1) : 0
        return result
    }
}

/// How the keyboard is given back to this Mac (UX-5).
enum ReleaseShortcut {
    static let escapeKey = "escapeReleasesControl"
    /// Unless the person chose to send Escape to the host
    static var escapeReleases: Bool { UserDefaults.standard.object(forKey: escapeKey) as? Bool ?? true }

    /// Ctrl+Option+Shift+Z, which can't be changed, so there is always a way out
    static func matches(_ keyCode: UInt16, _ modifiers: NSEvent.ModifierFlags) -> Bool {
        keyCode == 6 && modifiers.isSuperset(of: [.control, .option, .shift])
    }
}
