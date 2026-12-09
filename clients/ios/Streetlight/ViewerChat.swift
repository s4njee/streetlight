import SwiftUI

enum ViewerChatAction: Encodable, Equatable, Sendable {
    case since(UInt64), post(String)

    private enum Keys: String, CodingKey { case since = "Since", post = "Post" }
    func encode(to encoder: Encoder) throws {
        var values = encoder.container(keyedBy: Keys.self)
        switch self {
        case .since(let id): try values.encode(id, forKey: .since)
        case .post(let text): try values.encode(text, forKey: .post)
        }
    }

    static func accepts(_ text: String) -> Bool {
        text.utf8.count <= 2048 && !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && text.unicodeScalars.allSatisfy { $0.properties.generalCategory != .control || $0.value == 9 || $0.value == 10 }
    }
}

struct ViewerChatLine: Decodable, Equatable, Identifiable, Sendable {
    enum Author: String, Decodable, Sendable { case host = "Host", viewer = "Viewer" }
    let id: UInt64
    let author: Author
    let text: String
}

enum ViewerChatReply: Decodable, Equatable, Sendable {
    case page([ViewerChatLine]), posted, denied, closed, invalidText, rateLimited

    private enum Keys: String, CodingKey { case page = "Page", posted = "Posted" }
    init(from decoder: Decoder) throws {
        if let status = try? decoder.singleValueContainer().decode(String.self) {
            switch status {
            case "Denied": self = .denied
            case "InvalidText": self = .invalidText
            case "RateLimited": self = .rateLimited
            default: self = .closed
            }
            return
        }
        let record = try decoder.container(keyedBy: Keys.self)
        if record.contains(.posted) {
            _ = try record.decode(UInt64.self, forKey: .posted)
            self = .posted
        } else {
            self = .page(try record.decode([ViewerChatLine].self, forKey: .page))
        }
    }
}

struct ViewerChatSheet: View {
    @ObservedObject var model: ViewerModel
    let dismiss: () -> Void
    @State private var lines: [ViewerChatLine] = []
    @State private var latest: UInt64 = 0
    @State private var draft = ""
    @State private var notice: String?
    @State private var closed = false
    @State private var posting: Task<Void, Never>?

    private var available: Bool { model.chatAvailable && !closed }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                if available {
                    ScrollViewReader { scroll in
                        ScrollView {
                            VStack(alignment: .leading, spacing: 14) {
                                if lines.isEmpty { Text("No messages yet.").foregroundStyle(.secondary) }
                                ForEach(lines) { line in
                                    VStack(alignment: .leading, spacing: 4) {
                                        Text(line.author == .host ? "Desktop" : "You")
                                            .font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                                        Text(verbatim: line.text).textSelection(.enabled)
                                            .accessibilityIdentifier("chatMessage\(line.id)")
                                    }
                                    .id(line.id)
                                }
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(16)
                        }
                        .onChange(of: latest) { _, id in scroll.scrollTo(id, anchor: .bottom) }
                    }
                    Divider()
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Messages stay in this desktop session.").font(.caption).foregroundStyle(.secondary)
                        HStack(alignment: .bottom) {
                            TextField("Message", text: $draft, axis: .vertical).lineLimit(1...4)
                                .textFieldStyle(.roundedBorder).accessibilityIdentifier("chatDraft")
                            Button("Send", action: send).disabled(posting != nil || !ViewerChatAction.accepts(draft))
                                .frame(minWidth: 44, minHeight: 44)
                                .accessibilityIdentifier("sendChat")
                        }
                        if let notice { Text(notice).font(.footnote).foregroundStyle(.secondary) }
                    }
                    .padding(16)
                } else {
                    ContentUnavailableView("Chat is closed", systemImage: "bubble.left.and.exclamationmark.bubble.right",
                                           description: Text("The desktop is no longer sharing this conversation."))
                    .accessibilityIdentifier("chatClosed")
                }
            }
            .navigationTitle("Session chat")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { Button("Done", action: dismiss) }
        }
        .task(id: available) {
            guard available else { clear(); return }
            while !Task.isCancelled && available {
                await refresh()
                do { try await Task.sleep(for: .milliseconds(850)) } catch { return }
            }
        }
        .onDisappear { clear() }
    }

    private func refresh() async {
        let reply = await model.exchangeChat(.since(latest))
        guard available, !Task.isCancelled else { return }
        switch reply {
        case .page(let page):
            let unseen = page.filter { $0.id > latest }
            if let id = unseen.last?.id {
                lines = Array((lines + unseen).suffix(48))
                latest = id
            }
        case .denied, .closed: closed = true
        default: break
        }
    }

    private func send() {
        guard available, posting == nil, ViewerChatAction.accepts(draft) else { return }
        let text = draft
        posting = Task {
            let reply = await model.exchangeChat(.post(text))
            guard !Task.isCancelled else { return }
            defer { posting = nil }
            guard available else { return }
            switch reply {
            case .posted:
                if draft == text { draft = "" }
                notice = nil
                await refresh()
            case .denied, .closed: closed = true
            case .rateLimited: notice = "Wait a moment before sending another message."
            case .invalidText: notice = "Use plain text of up to 2 KiB."
            default: notice = "Could not send this message."
            }
        }
    }

    private func clear() {
        posting?.cancel()
        posting = nil
        draft = ""
        lines.removeAll()
        latest = 0
        notice = nil
    }
}
