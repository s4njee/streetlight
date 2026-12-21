import Foundation
import StreetlightCore
import UniformTypeIdentifiers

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

/// The transfer under way, held by the model so it outlives the Files sheet and a dropout
/// (DESK-4): when the connection drops in the middle, it waits, and goes on from its last chunk
/// once the viewer has reconnected to the same desktop. One item at a time.
@MainActor
final class ViewerFileTransfers: ObservableObject {
    struct Shown: Equatable {
        let name: String
        let sending: Bool
        var progress = FileJobProgress.Snapshot()
        /// The connection dropped: it goes on with the next stream.
        var paused = false
    }

    @Published private(set) var shown: Shown?
    @Published private(set) var message: String?
    /// A finished download, waiting in the app's workspace to be saved to Files.
    @Published private(set) var received: ViewerStagedFile?

    private struct Work {
        let job: FileJob
        let workspace: ViewerFileWorkspace
        let host: String
    }

    private var work: Work?
    private var progress: FileJobProgress?
    private var preparing: ViewerFileRun?
    private var running = false
    private struct Live {
        let peer: any ViewerPeer
        let media: ViewerMedia
        let host: String
        /// The stream as it is now: a resize gives it a new epoch.
        var session: ViewerFileSession { .init(peer: peer, media: media, epoch: media.epoch ?? 0) }
        func allows(_ direction: ViewerFileDirection) -> Bool { media.epoch != nil && peer.grant?.allowsFile(direction) == true }
    }

    private var live: Live?
    private var keep = false
    private var ticker: Task<Void, Never>?

    var busy: Bool { work != nil || preparing != nil }

    func streamStarted(_ peer: any ViewerPeer, media: ViewerMedia, host: String) {
        live = Live(peer: peer, media: media, host: host)
        keep = false
        guard let work, !running else { return }
        if work.host == host, shown?.paused == true { run(work) } else { drop() }
    }

    /// With `keep`, the viewer is reconnecting: a transfer the dropout stopped waits for it.
    func streamEnded(keep: Bool) {
        live = nil
        self.keep = keep
        guard !keep else { return }
        preparing?.cancel()
        progress?.stop()
        if !running { drop() }
    }

    /// Sends the item at `url`, from Files or a drop. A copy goes, made first in the app's workspace.
    func send(_ url: URL) {
        guard let live, live.allows(.send) else { message = ViewerFileError.unavailable.localizedDescription; return }
        guard !busy else { message = "A transfer is under way. Wait for it, or cancel it first."; return }
        message = nil
        let snapshotRun = ViewerFileRun { live.allows(.send) }
        preparing = snapshotRun
        shown = Shown(name: url.lastPathComponent, sending: true)
        Task.detached(priority: .utility) {
            let made = Result { () throws -> (FileJob, ViewerFileWorkspace) in
                let workspace = try ViewerFileWorkspace()
                let copy = try ViewerFileIO.snapshot(url, in: workspace, run: snapshotRun)
                return (try FileJob.send(copy), workspace)
            }
            await MainActor.run { self.prepared(made, run: snapshotRun, host: live.host) }
        }
    }

    /// Takes the first item dropped on the stream.
    func dropped(_ providers: [NSItemProvider]) -> Bool {
        guard let live, live.allows(.send), !busy, let provider = providers.first else { return false }
        let snapshotRun = ViewerFileRun { live.allows(.send) }
        preparing = snapshotRun
        message = providers.count > 1 ? "Sending the first of \(providers.count) items: drop one at a time." : nil
        let suggested = provider.suggestedName
        shown = Shown(name: suggested ?? "Dropped item", sending: true)
        // The provider's copy lasts only as long as its callback: copy it into the workspace there.
        _ = provider.loadFileRepresentation(forTypeIdentifier: UTType.item.identifier) { url, _ in
            let made = Result { () throws -> (FileJob, ViewerFileWorkspace) in
                guard let url else { throw ViewerFileError.provider }
                let workspace = try ViewerFileWorkspace()
                let copy = workspace.directory.appendingPathComponent(suggested.map { name in
                    url.pathExtension.isEmpty || name.hasSuffix(".\(url.pathExtension)") ? name : "\(name).\(url.pathExtension)"
                } ?? url.lastPathComponent)
                try FileManager.default.copyItem(at: url, to: copy)
                return (try FileJob.send(copy), workspace)
            }
            Task { @MainActor in self.prepared(made, run: snapshotRun, host: live.host) }
        }
        return true
    }

    /// Receives `offer` into a workspace, for the sheet to save to Files once it has arrived.
    func receive(_ offer: ViewerFileOffer) {
        guard let live, live.allows(.receive), !busy else { return }
        message = nil
        received = nil
        do {
            let workspace = try ViewerFileWorkspace()
            let job = try FileJob.receive(offerJSON: offer.json, into: workspace.directory)
            start(Work(job: job, workspace: workspace, host: live.host))
        } catch { message = Self.words(error) }
    }

    func cancel() {
        preparing?.cancel()
        guard let work else { return }
        progress?.stop()
        guard !running else { return }
        let session = live?.session
        Task.detached(priority: .utility) {
            if let session { session.peer.cancelFileJob(work.job, epoch: session.epoch) } else { work.job.cancel(nil, epoch: 0) }
        }
        drop()
        message = ViewerFileError.cancelled.localizedDescription
    }

    func discardReceived() { received = nil }

    private static func words(_ error: Error) -> String {
        (error as? LocalizedError)?.errorDescription ?? ViewerFileError.failed.localizedDescription
    }

    private func prepared(_ made: Result<(FileJob, ViewerFileWorkspace), Error>, run snapshotRun: ViewerFileRun, host: String) {
        guard preparing === snapshotRun else { return }
        preparing = nil
        switch made {
        case let .success((job, workspace)) where !snapshotRun.wasCancelled && live?.host == host:
            start(Work(job: job, workspace: workspace, host: host))
        case .success:
            shown = nil
            message = ViewerFileError.cancelled.localizedDescription
        case let .failure(error):
            shown = nil
            message = snapshotRun.wasCancelled ? ViewerFileError.cancelled.localizedDescription : Self.words(error)
        }
    }

    private func start(_ work: Work) {
        self.work = work
        shown = Shown(name: work.job.name, sending: work.job.sending, progress: .init(total: work.job.total))
        run(work)
    }

    private func run(_ work: Work) {
        guard let live else { return }
        let progress = FileJobProgress()
        self.progress = progress
        running = true
        shown?.paused = false
        ticker?.cancel()
        ticker = Task { [weak self] in
            while !Task.isCancelled {
                guard let self, self.running else { return }
                self.shown?.progress = progress.snapshot
                try? await Task.sleep(for: .milliseconds(150))
            }
        }
        let session = live.session
        Task.detached(priority: .utility) {
            let outcome = session.peer.runFileJob(work.job, epoch: session.epoch, progress: progress)
            await MainActor.run { self.finished(work, outcome) }
        }
    }

    private func finished(_ work: Work, _ outcome: FileJob.Outcome) {
        guard work.job === self.work?.job else { return }
        running = false
        ticker?.cancel()
        switch outcome {
        case .interrupted where keep || live != nil:
            shown?.paused = true
            // The new stream may already be up.
            if let live, live.host == work.host { run(work) }
        case .interrupted:
            drop()
            message = "The connection dropped, so the transfer ended."
        case .finished:
            message = work.job.sending ? "Item sent to the desktop." : "Download complete. Choose where to save it."
            if !work.job.sending { received = ViewerStagedFile(workspace: work.workspace, name: work.job.name) }
            drop()
        case .failed(let why):
            drop()
            message = why
        }
    }

    private func drop() {
        if let work, !running { Task.detached(priority: .utility) { work.job.cancel(nil, epoch: 0) } }
        work = nil
        progress = nil
        shown = nil
    }
}
