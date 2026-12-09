import AppKit
import StreetlightHost
import SwiftUI

struct HostFileTransfer: Decodable, Sendable {
    struct Manifest: Decodable, Sendable { let name: String }
    enum Phase: Decodable, Equatable, Sendable {
        case pending, ready, complete, failed(String)
        private enum Keys: String, CodingKey { case failed = "Failed" }

        init(from decoder: Decoder) throws {
            if let value = try? decoder.singleValueContainer().decode(String.self) {
                switch value {
                case "Pending": self = .pending
                case "Ready": self = .ready
                case "Complete": self = .complete
                default: self = .failed(value)
                }
            } else {
                self = .failed(try decoder.container(keyedBy: Keys.self).decode(String.self, forKey: .failed))
            }
        }

        var active: Bool { self == .pending || self == .ready }
        var label: String {
            switch self {
            case .pending: "Waiting for local approval"
            case .ready: "Approved · waiting for the viewer"
            case .complete: "Completed"
            case .failed(let code): HostFilesError(code).localizedDescription
            }
        }
    }

    let id: String
    let manifest: Manifest
    let phase: Phase
    let done, total: UInt64
}

struct HostFileSnapshot: Decodable, Sendable {
    let send_allowed, receive_allowed: Bool
    let incoming, outgoing: HostFileTransfer?
}

struct HostFilesError: LocalizedError, Sendable {
    let code: String
    init(_ code: String) { self.code = code }

    var errorDescription: String? {
        switch code {
        case "Denied", "NotFound", "NotReady": "This transfer is no longer available."
        case "Busy": "Finish or cancel the current offer first."
        case "DestinationExists": "An item already has that name. Nothing was replaced."
        case "Cancelled": "Transfer cancelled."
        case "SourceChanged": "The offered item changed. Make a new offer."
        case "InvalidManifest", "TooLarge": "This item contains an unsupported name, size, or link."
        default: "Could not complete file exchange. Check that the selected location is available."
        }
    }
}

final class HostFileSession: @unchecked Sendable {
    private let scope: OpaquePointer
    private static let worker = DispatchQueue(label: "dev.streetlight.host-files", qos: .utility)

    init(_ scope: OpaquePointer) { self.scope = scope }
    deinit { sl_host_files_free(scope) }

    func snapshot() -> HostFileSnapshot? {
        guard let json = Self.take(sl_host_files_status(scope)) else { return nil }
        return try? JSONDecoder().decode(HostFileSnapshot.self, from: Data(json.utf8))
    }

    func offer(_ url: URL) throws {
        try Self.coordinate(url, write: false) { selected in
            try Self.check(sl_host_files_offer(scope, selected.path))
        }
    }

    func approve(_ id: String, folder: URL, alternateName: String? = nil) throws {
        guard alternateName?.utf8.contains(0) != true else { throw HostFilesError("InvalidManifest") }
        try Self.coordinate(folder, write: true) { selected in
            if let alternateName { try Self.check(sl_host_files_approve(scope, id, selected.path, alternateName)) }
            else { try Self.check(sl_host_files_approve(scope, id, selected.path, nil)) }
        }
    }

    func cancel(_ transfer: HostFileTransfer, incoming: Bool) throws {
        try Self.check(sl_host_files_cancel(scope, incoming, transfer.id))
    }

    static func work<T: Sendable>(_ command: @escaping @Sendable () throws -> T) async -> Result<T, Error> {
        await withCheckedContinuation { continuation in
            worker.async { continuation.resume(returning: Result { try command() }) }
        }
    }

    private static func take(_ pointer: UnsafeMutablePointer<CChar>?) -> String? {
        guard let pointer else { return nil }
        defer { sl_host_string_free(pointer) }
        return String(cString: pointer)
    }

    private static func check(_ error: UnsafeMutablePointer<CChar>?) throws {
        if let code = take(error) { throw HostFilesError(code) }
    }

    private static func coordinate(_ url: URL, write: Bool, command: (URL) throws -> Void) throws {
        guard url.isFileURL else { throw HostFilesError("InvalidManifest") }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let coordinator = NSFileCoordinator()
        var coordinationError: NSError?
        var result: Result<Void, Error>?
        if write {
            coordinator.coordinate(writingItemAt: url, options: [], error: &coordinationError) { selected in
                result = Result { try command(selected) }
            }
        } else {
            coordinator.coordinate(readingItemAt: url, options: .withoutChanges, error: &coordinationError) { selected in
                result = Result { try command(selected) }
            }
        }
        guard coordinationError == nil, let result else { throw HostFilesError("Io") }
        try result.get()
    }
}

struct HostSessionFiles: View {
    @ObservedObject var host: MacHostModel
    let room: String
    @State private var files: HostFileSession?
    @State private var snapshot: HostFileSnapshot?
    @State private var busy = false
    @State private var notice: String?
    @State private var alternate: String?

    var body: some View {
        DisclosureGroup("Session files") {
            VStack(alignment: .leading, spacing: 10) {
                Text("The viewer only sees what you offer. Incoming requests need a destination and approval.")
                    .foregroundStyle(Chrome.muted)
                if let snapshot {
                    if snapshot.send_allowed {
                        if let outgoing = snapshot.outgoing { transfer(outgoing, incoming: false) }
                        if snapshot.outgoing?.phase.active != true {
                            Button("Offer file or folder…") { offer() }.buttonStyle(ChromeButton())
                        }
                    }
                    if snapshot.receive_allowed {
                        if let incoming = snapshot.incoming { transfer(incoming, incoming: true) }
                        else { Text("No incoming request.").foregroundStyle(Chrome.muted) }
                    }
                }
                if let notice { Text(notice).font(.caption).foregroundStyle(Chrome.amberText) }
            }.padding(.vertical, 8).disabled(busy)
        }
        .task(id: room) {
            guard let scope = host.files(room: room) else { return }
            files = scope
            while !Task.isCancelled {
                await refresh(scope)
                do { try await Task.sleep(for: .milliseconds(500)) } catch { return }
            }
        }
    }

    @ViewBuilder private func transfer(_ item: HostFileTransfer, incoming: Bool) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(incoming ? "Incoming request" : "Offered to viewer").font(.caption.weight(.semibold)).foregroundStyle(Chrome.muted)
            Text(verbatim: item.manifest.name).lineLimit(2)
            if item.phase == .ready && item.done > 0 && item.total > 0 {
                ProgressView(value: Double(item.done), total: Double(item.total))
            } else { Text(item.phase.label).font(.caption).foregroundStyle(Chrome.muted) }
            HStack {
                if incoming && item.phase == .pending {
                    Button("Choose destination…") { approve(item) }.buttonStyle(ChromeButton(prominent: true))
                    if alternate == item.id {
                        Button("Save a copy…") { approve(item, copy: true) }.buttonStyle(ChromeButton())
                    }
                }
                if item.phase.active {
                    Button(incoming && item.phase == .pending ? "Decline" : "Cancel transfer") {
                        perform { try $0.cancel(item, incoming: incoming) }
                    }.buttonStyle(ChromeButton())
                }
            }
        }
    }

    @MainActor private func refresh(_ scope: HostFileSession) async {
        let result = await HostFileSession.work { scope.snapshot() }
        guard !Task.isCancelled, files === scope else { return }
        if case let .success(value) = result { snapshot = value }
    }

    private func offer() {
        guard !busy, let scope = files else { return }
        busy = true
        Task {
            guard let url = await host.pickFileLocation(destination: false) else { busy = false; return }
            await execute(scope) { try $0.offer(url) }
        }
    }

    private func approve(_ item: HostFileTransfer, copy: Bool = false) {
        guard !busy, let scope = files else { return }
        busy = true
        Task {
            guard let url = await host.pickFileLocation(destination: true) else { busy = false; return }
            let name = copy ? Self.copyName(item.manifest.name) : nil
            await execute(scope, collisionID: item.id) { try $0.approve(item.id, folder: url, alternateName: name) }
        }
    }

    private func perform(_ command: @escaping @Sendable (HostFileSession) throws -> Void) {
        guard !busy, let scope = files else { return }
        busy = true
        Task { await execute(scope, command: command) }
    }

    @MainActor private func execute(_ scope: HostFileSession, collisionID: String? = nil,
                                    command: @escaping @Sendable (HostFileSession) throws -> Void) async {
        notice = nil
        let result = await HostFileSession.work { try command(scope) }
        await refresh(scope)
        busy = false
        switch result {
        case .success: alternate = nil
        case .failure(let error):
            let failure = (error as? HostFilesError) ?? HostFilesError("Io")
            alternate = failure.code == "DestinationExists" ? collisionID : nil
            notice = failure.localizedDescription
        }
    }

    private static func copyName(_ original: String) -> String {
        var result = "Copy of "
        for character in original {
            if result.utf8.count + String(character).utf8.count > 255 { break }
            result.append(character)
        }
        return result.trimmingCharacters(in: .whitespacesAndNewlines.union(.init(charactersIn: ".")))
    }
}
