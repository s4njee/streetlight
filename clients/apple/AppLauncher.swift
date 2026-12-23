import SwiftUI
#if canImport(UIKit)
import UIKit
#else
import AppKit
#endif

/// The host's apps as banner tiles, with the plain desktop first. Shared by the Mac and iOS
/// viewers; pictures come from the host (`sl_app_artwork`), never from the internet.
struct AppLauncher: View {
    let apps: [RemoteApp]
    let artwork: [String: Image]
    /// What this viewer shows now; nil is the desktop.
    let running: String?
    /// The game the host keeps running, which starting another one quits.
    var game: RemoteAppSession? = nil
    var quit: (() -> Void)? = nil
    /// What each game can have of its own (GAME-12)
    var choices: GameChoices? = nil
    let launch: (RemoteApp?) -> Void
    @State private var switching: RemoteApp?
    @State private var editing: RemoteApp?

    var body: some View {
        if let editing, let choices {
            GameSettingsForm(app: editing, choices: choices) { self.editing = nil }
        } else { launcher }
    }

    private var launcher: some View {
        VStack(spacing: 0) {
            if let game, let quit {
                HStack {
                    Text(game.live ? "\(game.name) is running" : "\(game.name) is kept running\(Self.left(game))")
                        .font(.callout).foregroundStyle(.secondary)
                    Spacer()
                    Button("Quit \(game.name)", role: .destructive, action: quit)
                        .accessibilityIdentifier("quitGame")
                }
                .padding([.horizontal, .top], 14)
            }
            grid
        }
        .confirmationDialog(switching.map { "Quit \(game?.name ?? "the game") and start \($0.name)?" } ?? "",
                            isPresented: Binding(get: { switching != nil }, set: { if !$0 { switching = nil } }),
                            titleVisibility: .visible) {
            Button("Quit and start", role: .destructive) {
                if let app = switching { launch(app) }
                switching = nil
            }
            Button("Cancel", role: .cancel) { switching = nil }
        } message: { Text("The host runs one game at a time.") }
    }

    private static func left(_ game: RemoteAppSession) -> String {
        guard let seconds = game.keep_seconds else { return "" }
        return ": it quits in \(max(1, (Int(seconds) + 59) / 60)) min unless resumed"
    }

    /// Starting another game while the host keeps one quits it: ask first.
    private func choose(_ app: RemoteApp?) {
        if let app, let game, game.id != app.id { switching = app; return }
        launch(app)
    }

    private var grid: some View {
        ScrollView {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 190), spacing: 12)], spacing: 12) {
                tile(nil)
                ForEach(apps) { tile($0) }
            }
            .padding(14)
        }
        .frame(minWidth: 420, idealWidth: 440, minHeight: 220, idealHeight: 440)
    }

    private func tile(_ app: RemoteApp?) -> some View {
        let name = app?.name ?? "Desktop"
        let current = running == app?.id
        let kept = app != nil && game?.id == app?.id && !current
        return Button { choose(app) } label: {
            Color.clear
                .aspectRatio(460 / 215, contentMode: .fit)
                .background { picture(app) }
                .overlay(alignment: .bottomLeading) {
                    HStack(alignment: .bottom) {
                        Text(name).font(.headline).lineLimit(2).multilineTextAlignment(.leading)
                        Spacer(minLength: 4)
                        if current { Image(systemName: "checkmark.circle.fill") }
                        else if kept { Text("Running").font(.caption.bold()).padding(.horizontal, 6).padding(.vertical, 2)
                            .background(.green.opacity(0.8), in: Capsule()) }
                    }
                    .foregroundStyle(.white)
                    .padding(8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(LinearGradient(colors: [.clear, .black.opacity(0.75)], startPoint: .top, endPoint: .bottom))
                }
                .clipShape(RoundedRectangle(cornerRadius: 8))
                .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(current ? Color.accentColor : .clear, lineWidth: 3))
                .contentShape(RoundedRectangle(cornerRadius: 8))
        }
        .buttonStyle(.plain)
        .accessibilityLabel(current ? "\(name), on screen" : kept ? "\(name), running, resume" : name)
        .accessibilityIdentifier("app-\(app?.id ?? "desktop")")
        .overlay(alignment: .topTrailing) {
            if let app, choices != nil {
                Button { editing = app } label: {
                    Image(systemName: "gearshape.fill").foregroundStyle(.white).padding(7).background(.black.opacity(0.55), in: Circle())
                }
                .buttonStyle(.plain).padding(6)
                .help("Settings for \(app.name)")
                .accessibilityLabel("Settings for \(app.name)")
                .accessibilityIdentifier("settings-\(app.id)")
            }
        }
    }

    @ViewBuilder private func picture(_ app: RemoteApp?) -> some View {
        if let app, let image = artwork[app.id] {
            image.resizable().scaledToFill()
        } else {
            LinearGradient(colors: app == nil ? [Color(white: 0.28), Color(white: 0.14)] : AppLauncher.colors(app!.id),
                           startPoint: .topLeading, endPoint: .bottomTrailing)
                .overlay {
                    if app == nil { Image(systemName: "desktopcomputer").font(.largeTitle).foregroundStyle(.white.opacity(0.5)) }
                }
        }
    }

    /// A steady colour pair per app, for tiles without a picture.
    static func colors(_ id: String) -> [Color] {
        let pairs: [(Double, Double)] = [(0.74, 0.32), (0.48, 0.24), (0.07, 0.29), (0.6, 0.33), (0.93, 0.29)]
        let pick = pairs[Int(id.utf8.reduce(UInt32(5381)) { ($0 &* 33) &+ UInt32($1) } % UInt32(pairs.count))]
        return [Color(hue: pick.0, saturation: 0.55, brightness: pick.1 + 0.12), Color(hue: pick.0, saturation: 0.6, brightness: pick.1 - 0.12)]
    }
}

extension Image {
    /// A picture the host sent for an app: JPEG or PNG only.
    init?(artwork data: Data) {
        guard data.starts(with: [0xff, 0xd8, 0xff]) || data.starts(with: [0x89, 0x50, 0x4e, 0x47]) else { return nil }
        #if canImport(UIKit)
        guard let image = UIImage(data: data) else { return nil }
        self.init(uiImage: image)
        #else
        guard let image = NSImage(data: data), image.isValid else { return nil }
        self.init(nsImage: image)
        #endif
    }
}
