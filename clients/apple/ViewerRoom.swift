import SwiftUI

/// The viewers of a stream (DESK-6), as the host says: the one in control first, then those
/// watching in the order they came. Asks show only to the viewer in control.
struct ViewerRoom: Decodable, Equatable {
    struct Viewer: Decodable, Equatable, Identifiable {
        let id: UInt64
        let name: String
        let control: Bool
        /// This device
        let you: Bool
        /// It saves the stream (DESK-15); missing from hosts before it
        var recording: Bool? = nil
    }
    struct Ask: Decodable, Equatable, Identifiable {
        let id: UInt64
        let name: String
        /// It asks for control; otherwise to watch
        let control: Bool
    }
    let viewers: [Viewer]
    let asking: [Ask]
    /// This device asked for control and waits for an answer
    let waiting: Bool

    var inControl: Bool { viewers.contains { $0.you && $0.control } }
    var controller: Viewer? { viewers.first { $0.control } }
    /// Asks this device hasn't seen in `old`
    func newAsks(since old: ViewerRoom?) -> [Ask] {
        let seen = Set(old?.asking.map(\.id) ?? [])
        return inControl ? asking.filter { !seen.contains($0.id) } : []
    }
}

/// Who is in the stream and what this device can do there: answer asks and give control while in
/// control, ask for control while watching.
struct ViewersList: View {
    let room: ViewerRoom
    var message: String?
    let answer: (ViewerRoom.Ask, Bool) -> Void
    let give: (ViewerRoom.Viewer) -> Void
    let askControl: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Viewers").font(.headline)
            ForEach(room.asking) { ask in
                ViewerAskRow(ask: ask, answer: answer)
            }
            ForEach(room.viewers) { viewer in
                HStack(spacing: 8) {
                    Text(viewer.name + (viewer.you ? " (you)" : "")).lineLimit(1)
                    Text((viewer.control ? "in control" : "watching") + (viewer.recording == true ? " · recording" : "")).foregroundStyle(.secondary)
                    Spacer(minLength: 12)
                    if room.inControl && !viewer.control {
                        Button("Give control") { give(viewer) }.accessibilityIdentifier("give-control-\(viewer.id)")
                    }
                }
            }
            if !room.inControl && !room.viewers.isEmpty {
                if room.waiting {
                    Text("You asked for control: waiting for an answer.").foregroundStyle(.secondary)
                } else {
                    Button("Ask for control") { askControl() }.accessibilityIdentifier("ask-control")
                }
            }
            if room.inControl && room.viewers.count < 2 {
                Text("Nobody else is watching. Others who ask show up here.").foregroundStyle(.secondary)
            }
            if let message { Text(message).foregroundStyle(.secondary) }
        }
    }
}

/// One ask, with its answers.
struct ViewerAskRow: View {
    let ask: ViewerRoom.Ask
    let answer: (ViewerRoom.Ask, Bool) -> Void

    var body: some View {
        HStack(spacing: 8) {
            Text(ask.control ? "\(ask.name) asks for control" : "\(ask.name) asks to watch").lineLimit(2)
            Spacer(minLength: 12)
            Button("Allow") { answer(ask, true) }.accessibilityIdentifier("allow-\(ask.id)")
            Button("Refuse") { answer(ask, false) }.accessibilityIdentifier("refuse-\(ask.id)")
        }
    }
}
