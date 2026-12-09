import SwiftUI

struct HostChatLine: Decodable, Identifiable {
    let id: UInt64
    let author: String
    let text: String
}

enum HostChatReply: Decodable {
    case page([HostChatLine]), posted, rateLimited, invalidText, closed

    private enum CodingKeys: String, CodingKey { case page = "Page", posted = "Posted" }

    init(from decoder: Decoder) throws {
        if let value = try? decoder.singleValueContainer().decode(String.self) {
            switch value {
            case "RateLimited": self = .rateLimited
            case "InvalidText": self = .invalidText
            default: self = .closed
            }
            return
        }
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        self = fields.contains(.posted) ? .posted : .page(try fields.decode([HostChatLine].self, forKey: .page))
    }
}

struct HostSessionChat: View {
    let room: String
    let exchange: @MainActor (Any) -> HostChatReply?
    @State private var expanded = false
    @State private var lines: [HostChatLine] = []
    @State private var after: UInt64 = 0
    @State private var draft = ""
    @State private var notice: String?

    var body: some View {
        DisclosureGroup("Session chat", isExpanded: $expanded) {
            VStack(alignment: .leading, spacing: 9) {
                Text("Messages stay in this session.").foregroundStyle(Chrome.muted)
                if lines.isEmpty { Text("No messages yet.").foregroundStyle(Chrome.muted) }
                else {
                    ScrollViewReader { reader in
                        ScrollView {
                            VStack(alignment: .leading, spacing: 5) {
                                ForEach(lines) { line in
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(line.author == "Host" ? "You" : "Viewer").font(.caption).foregroundStyle(Chrome.muted)
                                        Text(verbatim: line.text).textSelection(.enabled)
                                    }.id(line.id)
                                }
                            }.frame(maxWidth: .infinity, alignment: .leading)
                        }.frame(maxHeight: 140)
                            .onChange(of: after) { _, next in reader.scrollTo(next, anchor: .bottom) }
                    }
                }
                TextField("Message", text: $draft, axis: .vertical).lineLimit(1...3).textFieldStyle(.roundedBorder)
                HStack {
                    Button("Send", action: post).buttonStyle(ChromeButton(prominent: true)).disabled(!validDraft)
                    Button("End chat") { _ = exchange("End") }.buttonStyle(ChromeButton())
                }
                if let notice { Text(notice).font(.caption).foregroundStyle(Chrome.muted) }
            }.padding(.vertical, 7)
        }.task(id: expanded) {
            guard expanded else { return }
            while !Task.isCancelled {
                if case let .page(next)? = exchange(["Since": after]), let end = next.last {
                    lines = Array((lines + next).suffix(48))
                    after = end.id
                }
                do { try await Task.sleep(for: .milliseconds(800)) }
                catch { return }
            }
        }
    }

    private var validDraft: Bool {
        draft.utf8.count <= 2048 && !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private func post() {
        guard validDraft else { return }
        switch exchange(["Post": draft]) {
        case .posted?: draft = ""; notice = nil
        case .rateLimited?: notice = "Wait a moment before sending another message."
        case .invalidText?: notice = "Use plain text of up to 2 KiB."
        default: notice = "Could not send this message."
        }
    }
}
