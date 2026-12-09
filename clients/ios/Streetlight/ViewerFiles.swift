import Foundation
import StreetlightCore

enum ViewerFileDirection { case send, receive }

struct ViewerFileOffer: Equatable, Sendable {
    private struct Description: Decodable {
        struct Manifest: Decodable {
            struct Contents: Decodable {
                struct File: Decodable { let size: UInt64 }
                struct Entry: Decodable { let kind: Kind }
                struct Kind: Decodable {
                    let file: File?
                    enum CodingKeys: String, CodingKey { case file = "File" }
                    init(from decoder: Decoder) throws {
                        if (try? decoder.singleValueContainer().decode(String.self)) == "Directory" { file = nil }
                        else { file = try decoder.container(keyedBy: CodingKeys.self).decode(File.self, forKey: .file) }
                    }
                }
                let file: File?
                let folder: [Entry]?
                enum CodingKeys: String, CodingKey { case file = "File", folder = "Folder" }
            }
            let name: String
            let contents: Contents
        }
        let id: UInt64
        let manifest: Manifest
    }

    let json: String
    let name: String
    let size: UInt64
    let isFolder: Bool

    static func read(_ json: String) throws -> Self? {
        guard let value = try JSONDecoder().decode(Description?.self, from: Data(json.utf8)) else { return nil }
        let content = value.manifest.contents
        let name = value.manifest.name
        guard value.id != 0, !name.isEmpty, name != ".", name != "..", !name.contains("/"), !name.contains("\\") else {
            throw ViewerFileError.invalidItem
        }
        if let file = content.file, content.folder == nil {
            return .init(json: json, name: name, size: file.size, isFolder: false)
        }
        guard let entries = content.folder, content.file == nil else { throw ViewerFileError.invalidItem }
        let total = try entries.reduce(UInt64(0)) { current, entry in
            let (size, overflow) = current.addingReportingOverflow(entry.kind.file?.size ?? 0)
            guard !overflow else { throw ViewerFileError.invalidItem }
            return size
        }
        return .init(json: json, name: name, size: total, isFolder: true)
    }
}

enum ViewerFileError: LocalizedError, Equatable {
    case unavailable, provider, invalidItem, collision, cancelled, denied, offerChanged, timedOut, failed

    init(core: String?) {
        switch core {
        case "DestinationExists": self = .collision
        case "Cancelled": self = .cancelled
        case "Denied", "file transfer permission not granted": self = .denied
        case "OfferChanged", "SourceChanged": self = .offerChanged
        case "InvalidManifest", "TooLarge": self = .invalidItem
        case "ApprovalTimedOut": self = .timedOut
        default: self = .failed
        }
    }

    var errorDescription: String? {
        switch self {
        case .unavailable: "There is no offered item or file access has ended."
        case .provider: "Files could not open this location. Make sure the item is available from its provider."
        case .invalidItem: "This item has an unsupported name, size, or linked file."
        case .collision: "An item with this name already exists. Nothing was replaced."
        case .cancelled: "Transfer cancelled."
        case .denied: "The desktop no longer allows this transfer."
        case .offerChanged: "The offered item changed. Check the offer again."
        case .timedOut: "The desktop did not approve the transfer in time."
        case .failed: "The file transfer did not complete."
        }
    }
}

final class ViewerFileRun: @unchecked Sendable {
    struct Progress { let waiting: Bool; let done, total: UInt64 }
    private let lock = NSLock()
    private var cancelled = false
    private var snapshot = Progress(waiting: false, done: 0, total: 0)
    private let allowed: @Sendable () -> Bool

    init(allowed: @escaping @Sendable () -> Bool) { self.allowed = allowed }
    var progress: Progress { lock.withLock { snapshot } }
    var wasCancelled: Bool { lock.withLock { cancelled } }
    var active: Bool { !wasCancelled && allowed() }
    func cancel() { lock.withLock { cancelled = true } }
    func update(stage: UInt8, done: UInt64, total: UInt64) -> Bool {
        guard allowed() else { return false }
        return lock.withLock {
            guard !cancelled else { return false }
            snapshot = .init(waiting: stage == 1, done: done, total: total)
            return true
        }
    }
}

let viewerFileProgress: sl_file_progress_cb = { context, stage, done, total in
    guard let context else { return false }
    return Unmanaged<ViewerFileRun>.fromOpaque(context).takeUnretainedValue().update(stage: stage, done: done, total: total)
}

/// A workspace can outlive a sheet while a synchronous call finishes cancelling.
/// The final owner deletes its whole private, non-backed-up temporary directory.
final class ViewerFileWorkspace: @unchecked Sendable {
    let directory: URL

    private static let cleanStartup: Void = {
        let manager = FileManager.default
        let prefix = "streetlight-file-"
        let stale = (try? manager.contentsOfDirectory(at: manager.temporaryDirectory, includingPropertiesForKeys: nil)) ?? []
        for url in stale where url.lastPathComponent.hasPrefix(prefix) {
            guard UUID(uuidString: String(url.lastPathComponent.dropFirst(prefix.count))) != nil else { continue }
            try? manager.removeItem(at: url)
        }
    }()

    static func purgePreviousStaging() { _ = cleanStartup }

    init() throws {
        Self.purgePreviousStaging()
        var path = FileManager.default.temporaryDirectory.appendingPathComponent("streetlight-file-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: path, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700, .protectionKey: FileProtectionType.complete])
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? path.setResourceValues(values)
        directory = path
    }

    deinit { try? FileManager.default.removeItem(at: directory) }
}

struct ViewerStagedFile: Sendable {
    let workspace: ViewerFileWorkspace
    let name: String
    var url: URL { workspace.directory.appendingPathComponent(name) }
}

enum ViewerFileIO {
    static func copyLocal(_ source: URL, to directory: URL, name: String? = nil, run: ViewerFileRun) throws {
        guard run.active else { throw ViewerFileError.cancelled }
        var error: UnsafeMutablePointer<CChar>?
        let ctx = Unmanaged.passUnretained(run).toOpaque()
        let copied = withExtendedLifetime(run) {
            if let name { return sl_file_copy(source.path, directory.path, name, viewerFileProgress, ctx, &error) }
            return sl_file_copy(source.path, directory.path, nil, viewerFileProgress, ctx, &error)
        }
        guard copied else { throw ViewerFileError(core: CoreClient.take(error)) }
    }

    static func snapshot(_ picked: URL, in workspace: ViewerFileWorkspace, run: ViewerFileRun) throws -> URL {
        try coordinate(picked, writing: false) { url in
            try copyLocal(url, to: workspace.directory, name: picked.lastPathComponent, run: run)
        }
        return workspace.directory.appendingPathComponent(picked.lastPathComponent)
    }

    static func save(_ file: ViewerStagedFile, in picked: URL, name: String?, run: ViewerFileRun) throws {
        try coordinate(picked, writing: true) { directory in
            try copyLocal(file.url, to: directory, name: name, run: run)
        }
    }

    private static func coordinate(_ url: URL, writing: Bool, _ work: (URL) throws -> Void) throws {
        guard url.isFileURL else { throw ViewerFileError.provider }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        // Files can select a document in this app's own sandbox, which needs no extension.
        let home = URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true).resolvingSymlinksInPath().path
        let local = url.resolvingSymlinksInPath().path.hasPrefix(home + "/")
        guard scoped || local else { throw ViewerFileError.provider }
        var coordinationError: NSError?
        var result: Result<Void, Error>?
        let coordinator = NSFileCoordinator()
        if writing {
            coordinator.coordinate(writingItemAt: url, options: [], error: &coordinationError) { coordinated in
                result = Result { try work(coordinated) }
            }
        } else {
            coordinator.coordinate(readingItemAt: url, options: .withoutChanges, error: &coordinationError) { coordinated in
                result = Result { try work(coordinated) }
            }
        }
        guard coordinationError == nil, let result else { throw ViewerFileError.provider }
        try result.get()
    }
}

struct ViewerFileSession: Sendable {
    let peer: any ViewerPeer
    let media: ViewerMedia
    let epoch: UInt64

    func allows(_ direction: ViewerFileDirection) -> Bool {
        media.epoch == epoch && peer.grant?.allowsFile(direction) == true
    }

    func run(_ direction: ViewerFileDirection) -> ViewerFileRun {
        ViewerFileRun { allows(direction) }
    }
}
