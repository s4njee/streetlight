import SwiftUI

/// What this viewer remembers for one game (GAME-12), as the core keeps it. One left out is as for
/// everything else.
struct GameSettings: Codable, Equatable {
    var size: [Int]? = nil
    var fps: Int? = nil
    var bitrate_kbps: Int? = nil
    /// The core's name for a video codec
    var codec: String? = nil
    /// Controllers: "buttons" swaps A with B and X with Y, "sticks" the two sticks, "both" does both
    var pads: String? = nil

    init() {}

    init(json: String?) {
        self = json.flatMap { try? JSONDecoder().decode(GameSettings.self, from: Data($0.utf8)) } ?? GameSettings()
    }

    var json: String { (try? JSONEncoder().encode(self)).map { String(decoding: $0, as: UTF8.self) } ?? "{}" }
}

/// What a game's settings offer on this viewer, and where they are kept.
struct GameChoices {
    struct Picture: Hashable {
        let label: String
        let size: [Int], fps: Int
    }

    let pictures: [Picture]
    let bitrates: [(label: String, kbps: Int)]
    let codecs: [(label: String, name: String)]
    let load: (String) -> GameSettings
    /// Why it could not be kept, or nil
    let save: (String, GameSettings) -> String?
}

struct GameSettingsForm: View {
    let app: RemoteApp
    let choices: GameChoices
    let close: () -> Void
    @State private var settings: GameSettings
    @State private var problem: String?

    init(app: RemoteApp, choices: GameChoices, close: @escaping () -> Void) {
        (self.app, self.choices, self.close) = (app, choices, close)
        _settings = State(initialValue: choices.load(app.id))
    }

    private var picture: Binding<GameChoices.Picture?> {
        Binding(get: { choices.pictures.first { $0.size == settings.size && $0.fps == settings.fps } },
                set: { (settings.size, settings.fps) = ($0?.size, $0?.fps) })
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(app.name).font(.headline)
            Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 10) {
                row("Picture", selection: picture) {
                    Text("As for the desktop").tag(GameChoices.Picture?.none)
                    ForEach(choices.pictures, id: \.self) { Text($0.label).tag(Optional($0)) }
                }
                row("Quality", selection: $settings.bitrate_kbps) {
                    Text("As for the desktop").tag(Int?.none)
                    ForEach(choices.bitrates, id: \.kbps) { Text($0.label).tag(Optional($0.kbps)) }
                }
                row("Video", selection: $settings.codec) {
                    Text("As for the desktop").tag(String?.none)
                    ForEach(choices.codecs, id: \.name) { Text($0.label).tag(Optional($0.name)) }
                }
                row("Controllers", selection: $settings.pads) {
                    Text("As they are").tag(String?.none)
                    Text("Nintendo buttons (A with B, X with Y)").tag(Optional("buttons"))
                    Text("Sticks swapped").tag(Optional("sticks"))
                    Text("Both").tag(Optional("both"))
                }
            }
            Text("The picture changes the next time the game starts. One the host keeps running stays as it is until it is quit.")
                .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            if let problem { Text(problem).font(.callout).foregroundStyle(.red) }
            HStack {
                Spacer()
                Button("Cancel", role: .cancel, action: close)
                Button("Save") {
                    problem = choices.save(app.id, settings)
                    if problem == nil { close() }
                }
                .buttonStyle(.borderedProminent)
                .accessibilityIdentifier("saveGameSettings")
            }
        }
        .padding(18)
        .frame(minWidth: 360, idealWidth: 440)
    }

    private func row<Value: Hashable, Options: View>(_ title: String, selection: Binding<Value>, @ViewBuilder options: () -> Options) -> some View {
        GridRow {
            Text(title)
            Picker(title, selection: selection, content: options).labelsHidden().pickerStyle(.menu)
        }
    }
}
