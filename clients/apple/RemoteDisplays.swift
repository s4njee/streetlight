import Foundation

struct RemoteDisplayList: Decodable, Sendable {
    struct Display: Identifiable, Decodable, Sendable {
        let id, name: String
        let width, height, pixel_width, pixel_height, x, y, rotation: Int
    }
    let displays: [Display]
    let default_id: String?
    let all: Bool
    let max_width, max_height: Int

    var defaultTarget: RemoteDisplayTarget? {
        default_id.map(RemoteDisplayTarget.display).flatMap { allows($0) ? $0 : nil }
    }

    var allowsAll: Bool { all && displays.count > 1 }

    func allows(_ target: RemoteDisplayTarget) -> Bool {
        switch target {
        case .all: allowsAll
        case let .display(id): displays.contains { $0.id == id }
        case .match: false
        }
    }

    /// Hit-test an All Displays composite in host logical coordinates. Physical
    /// pixels may use different DPI and rotation on each host monitor.
    func containsCompositePoint(x: Double, y: Double) -> Bool {
        guard x.isFinite, y.isFinite, (0...1).contains(x), (0...1).contains(y) else { return false }
        let regions = displays.filter { $0.width > 0 && $0.height > 0 }
        guard let left = regions.map(\.x).min(), let top = regions.map(\.y).min(),
              let right = regions.map({ Double($0.x) + Double($0.width) }).max(),
              let bottom = regions.map({ Double($0.y) + Double($0.height) }).max() else { return false }
        let px = Double(left) + x * max(0, right - Double(left) - 1)
        let py = Double(top) + y * max(0, bottom - Double(top) - 1)
        return regions.contains {
            px >= Double($0.x) && px < Double($0.x) + Double($0.width) &&
                py >= Double($0.y) && py < Double($0.y) + Double($0.height)
        }
    }
}

/// Monitors for the host to make, matching the viewer's own (DESK-7): places in points from the
/// top left of the viewer's desktop, sizes in pixels, and scales in 120ths.
struct MonitorLayout: Hashable, Sendable, Codable {
    struct Monitor: Hashable, Sendable, Codable {
        let x, y, pixel_width, pixel_height, scale_120: Int
    }
    let monitors: [Monitor]
}

enum RemoteDisplayTarget: Hashable, Sendable, Encodable {
    case display(String)
    case all
    /// Monitors the host makes to match the viewer's, streamed as one picture (DESK-7)
    case match(MonitorLayout)

    private enum Key: String, CodingKey { case display = "Display", match = "Match" }
    func encode(to encoder: Encoder) throws {
        switch self {
        case .all:
            var value = encoder.singleValueContainer()
            try value.encode("All")
        case let .display(id):
            var value = encoder.container(keyedBy: Key.self)
            try value.encode(id, forKey: .display)
        case let .match(layout):
            var value = encoder.container(keyedBy: Key.self)
            try value.encode(layout, forKey: .match)
        }
    }
}


/// An entry in the host's app list. "desktop" is the plain desktop, which the viewers offer on
/// their own, so `launchable` leaves it out. The host lists other entries only to devices it
/// allows to start apps.
struct RemoteApp: Identifiable, Decodable, Equatable, Sendable {
    let id, name: String

    static func launchable(_ json: String) -> [RemoteApp] {
        let all = (try? JSONDecoder().decode([RemoteApp].self, from: Data(json.utf8))) ?? []
        return all.filter { $0.id != "desktop" && !$0.id.isEmpty }
    }
}

/// The game the host keeps running for viewers (GAME-2): `live` on a stream now, or kept for
/// `keep_seconds` after its stream stopped, to be resumed by starting the same app.
struct RemoteAppSession: Decodable, Equatable, Sendable {
    let id, name: String
    let live: Bool
    let keep_seconds: UInt32?

    /// From `sl_app_session_json`: nil for `null` or anything unreadable.
    static func decode(_ json: String) -> RemoteAppSession? {
        try? JSONDecoder().decode(RemoteAppSession?.self, from: Data(json.utf8)) ?? nil
    }

    /// Whether a viewer coming back for `app` should resume it: kept, not live on another viewer,
    /// and with time left to start it.
    func resumes(_ app: String?) -> Bool { app == id && !live && (keep_seconds ?? 0) >= 3 }
}
