import SwiftUI

/// The viewer's side of session chat: the same wire as the iPad and Android viewers.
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

/// Clipboard, files and chat for the stream on screen, in a popover from the toolbar. Chat is pulled,
/// never pushed, so it polls only while this is open.
struct ViewerSessionPanel: View {
    @ObservedObject var model: ViewerModel
    @State private var lines: [ViewerChatLine] = []
    @State private var after: UInt64 = 0
    @State private var draft = ""
    @State private var notice: String?
    @State private var closed = false
    @State private var sending = false
    private static let offline = "Chat is temporarily unavailable."

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Clipboard").font(.headline)
            if model.canCopyHostText || model.canSendText {
                HStack {
                    if model.canCopyHostText {
                        Button(model.richClipboard ? "Copy the host's clipboard here" : "Copy host text here") { model.copyHostText() }
                    }
                    if model.canSendText { Button("Send my clipboard to the host") { model.sendClipboardText() } }
                }.buttonStyle(ChromeButton()).disabled(model.clipboardBusy)
                if let message = model.clipboardMessage {
                    Text(message).font(.caption).foregroundStyle(Chrome.muted)
                }
            } else {
                Text("This Mac can't use the host's clipboard.").foregroundStyle(Chrome.muted)
            }
            Divider()
            ViewerFilesSection(files: model.files)
            Divider()
            Text("Chat").font(.headline)
            if model.canChat || closed { chat } else {
                Text("Chat isn't available for this Mac on this host.").foregroundStyle(Chrome.muted)
            }
        }
        .padding(16)
        .frame(width: 380)
        .task(id: model.canChat) {
            guard model.canChat else { return }
            while !Task.isCancelled && !closed {
                switch await model.chat(.since(after)) {
                case .page(let next)?:
                    if notice == Self.offline { notice = nil }
                    if let last = next.last {
                        lines = Array((lines + next).suffix(48))
                        after = last.id
                    }
                case .closed?: close("The host ended chat.")
                case .denied?: close("The host no longer allows chat for this Mac.")
                case nil: if !Task.isCancelled { notice = Self.offline }
                default: break
                }
                try? await Task.sleep(for: .milliseconds(750))
            }
        }
    }

    private var chat: some View {
        VStack(alignment: .leading, spacing: 8) {
            if lines.isEmpty {
                Text("No messages yet. Messages stay in this session.").foregroundStyle(Chrome.muted)
            } else {
                ScrollViewReader { reader in
                    ScrollView {
                        VStack(alignment: .leading, spacing: 6) {
                            ForEach(lines) { line in
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(line.author == .host ? "Host" : "You").font(.caption).foregroundStyle(Chrome.muted)
                                    Text(verbatim: line.text).textSelection(.enabled)
                                }.id(line.id)
                            }
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 220)
                    .onChange(of: after) { _, next in reader.scrollTo(next, anchor: .bottom) }
                }
            }
            if !closed {
                HStack {
                    TextField("Message the host", text: $draft).textFieldStyle(.roundedBorder).onSubmit(send)
                    Button("Send", action: send).buttonStyle(ChromeButton(prominent: true))
                        .disabled(sending || !ViewerChatAction.accepts(draft))
                }
            }
            if let notice { Text(notice).font(.caption).foregroundStyle(Chrome.muted) }
        }
    }

    private func close(_ message: String) {
        closed = true
        notice = message
    }

    private func send() {
        let text = draft
        guard !sending, !closed, ViewerChatAction.accepts(text) else { return }
        sending = true
        Task {
            let reply = await model.chat(.post(text))
            sending = false
            switch reply {
            case .posted?:
                if draft == text { draft = "" }
                notice = nil
            case .rateLimited?: notice = "Wait a moment before sending another message."
            case .invalidText?: notice = "Enter a message of up to 2 KiB."
            case .closed?: close("The host ended chat.")
            case .denied?: close("The host no longer allows chat for this Mac.")
            default: notice = "Couldn't confirm the message was delivered."
            }
        }
    }
}
