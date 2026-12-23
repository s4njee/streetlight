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
        /// It watches and plays with its own controllers, or asks to (GAME-13); missing from hosts
        /// that take controllers from one viewer
        var playing: Bool? = nil
        var asks_to_play: Bool? = nil
    }
    /// What this device may do about playing
    struct Play: Decodable, Equatable {
        let you: Bool
        let waiting: Bool
        /// The host lets this device use controllers
        let allowed: Bool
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
    var play: Play? = nil

    /// This device watches, and its controllers play
    var playsAlong: Bool { !inControl && play?.you == true }
    var askingToPlay: [Viewer] { inControl ? viewers.filter { $0.asks_to_play == true } : [] }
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
    let askToPlay: () -> Void
    let letPlay: (ViewerRoom.Viewer, Bool) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Viewers").font(.headline)
            ForEach(room.asking) { ask in
                ViewerAskRow(ask: ask, answer: answer)
            }
            ForEach(room.askingToPlay) { viewer in PlayAskRow(viewer: viewer, answer: letPlay) }
            ForEach(room.viewers) { viewer in
                HStack(spacing: 8) {
                    Text(viewer.name + (viewer.you ? " (you)" : "")).lineLimit(1)
                    Text((viewer.control ? "in control" : viewer.playing == true ? "playing" : "watching") + (viewer.recording == true ? " · recording" : "")).foregroundStyle(.secondary)
                    Spacer(minLength: 12)
                    if room.inControl && !viewer.control {
                        if let playing = viewer.playing {
                            Button(playing ? "Stop playing" : "Let play") { letPlay(viewer, !playing) }.accessibilityIdentifier("play-\(viewer.id)")
                        }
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
                if let play = room.play {
                    if play.you {
                        Text("Your controllers play in the stream.").foregroundStyle(.secondary)
                        if let you = room.viewers.first(where: \.you) {
                            Button("Stop playing") { letPlay(you, false) }.accessibilityIdentifier("stop-playing")
                        }
                    } else if play.waiting {
                        Text("You asked to play: waiting for an answer.").foregroundStyle(.secondary)
                    } else if play.allowed {
                        Button("Ask to play") { askToPlay() }.accessibilityIdentifier("ask-to-play")
                    } else {
                        Text("To play along, allow Controllers for this device on the host's page.").foregroundStyle(.secondary)
                    }
                }
            }
            if room.inControl && room.viewers.count < 2 {
                Text("Nobody else is watching. Others who ask show up here.").foregroundStyle(.secondary)
            }
            if let message { Text(message).foregroundStyle(.secondary) }
        }
    }
}

/// A watcher asks to play with its own controllers.
struct PlayAskRow: View {
    let viewer: ViewerRoom.Viewer
    let answer: (ViewerRoom.Viewer, Bool) -> Void

    var body: some View {
        HStack(spacing: 8) {
            Text("\(viewer.name) asks to play with a controller").lineLimit(2)
            Spacer(minLength: 12)
            Button("Allow") { answer(viewer, true) }.accessibilityIdentifier("allow-play-\(viewer.id)")
            Button("Refuse") { answer(viewer, false) }.accessibilityIdentifier("refuse-play-\(viewer.id)")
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
