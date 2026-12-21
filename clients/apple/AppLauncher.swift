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
    let running: String?
    let launch: (RemoteApp?) -> Void

    var body: some View {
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
        return Button { launch(app) } label: {
            Color.clear
                .aspectRatio(460 / 215, contentMode: .fit)
                .background { picture(app) }
                .overlay(alignment: .bottomLeading) {
                    HStack(alignment: .bottom) {
                        Text(name).font(.headline).lineLimit(2).multilineTextAlignment(.leading)
                        Spacer(minLength: 4)
                        if current { Image(systemName: "checkmark.circle.fill") }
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
        .accessibilityLabel(current ? "\(name), running" : name)
        .accessibilityIdentifier("app-\(app?.id ?? "desktop")")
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
