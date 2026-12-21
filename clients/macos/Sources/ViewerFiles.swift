import AppKit
import Foundation
import SwiftUI

/// Files between this Mac and the host (DESK-4): one item at a time, chosen in the session panel
/// or dropped on the stream. A transfer the connection drops in the middle of waits, and goes on
/// from its last chunk once the viewer has reconnected to the same host.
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
    @Published private(set) var offer: FileOfferSummary?
    @Published private(set) var checking = false
    @Published private(set) var canSend = false
    @Published private(set) var canReceive = false

    private var job: FileJob?
    private var progress: FileJobProgress?
    private var running = false
    /// The host the job belongs to: it resumes only with that host.
    private var host: String?
    /// The stream on screen, and the host it is from.
    private var live: (peer: CorePeer, epoch: UInt64, host: String)?
    private var keep = false
    private var ticker: Timer?

    var busy: Bool { job != nil }

    func streamStarted(_ peer: CorePeer, epoch: UInt64, host fingerprint: String, send: Bool, receive: Bool) {
        live = (peer, epoch, fingerprint)
        canSend = send
        canReceive = receive
        keep = false
        guard let job, !running else { return }
        if host == fingerprint, shown?.paused == true { run(job) } else { drop() }
    }

    func accessChanged(send: Bool, receive: Bool) { canSend = send; canReceive = receive }

    /// A resize restarted the stream under a new epoch: a running job follows it by itself.
    func streamRestarted(epoch: UInt64) { live?.epoch = epoch }

    /// The stream ended. With `keep`, the viewer is reconnecting: a transfer the dropout stopped
    /// waits for the next stream. Otherwise it ends.
    func streamEnded(keep: Bool) {
        live = nil
        offer = nil
        canSend = false
        canReceive = false
        self.keep = keep
        if !keep, job != nil {
            progress?.stop()
            if !running { drop() }
        }
    }

    func send(_ url: URL) {
        guard let live, canSend else { return }
        guard job == nil else { message = "A transfer is under way. Wait for it, or cancel it first."; return }
        message = nil
        let accessing = url.startAccessingSecurityScopedResource()
        Task.detached(priority: .utility) {
            let made = Result { try FileJob.send(url) }
            await MainActor.run {
                if accessing { url.stopAccessingSecurityScopedResource() }
                guard self.live?.epoch == live.epoch, self.job == nil else { return }
                switch made {
                case .success(let job): self.start(job, host: live.host)
                case .failure(let error): self.message = error.localizedDescription
                }
            }
        }
    }

    func choose() {
        let panel = NSOpenPanel()
        panel.message = "Send a file or folder to the host"
        panel.prompt = "Send"
        panel.canChooseFiles = true
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = false
        if panel.runModal() == .OK, let url = panel.url { send(url) }
    }

    /// Dropped on the stream: the first item goes.
    func dropped(_ urls: [URL]) -> Bool {
        guard canSend, let first = urls.first else { return false }
        send(first)
        if urls.count > 1 { message = "Sending the first of \(urls.count) items: drop one at a time." }
        return true
    }

    func checkOffer() {
        guard let live, canReceive, !checking else { return }
        checking = true
        message = nil
        Task.detached(priority: .utility) {
            let found = Result { try live.peer.offeredFile(epoch: live.epoch).map(FileOfferSummary.init(json:)) }
            await MainActor.run {
                self.checking = false
                guard self.live?.epoch == live.epoch else { return }
                switch found {
                case .success(let offer?): self.offer = offer
                case .success(nil): self.offer = nil; self.message = "The host isn't offering a file."
                case .failure(let error): self.offer = nil; self.message = error.localizedDescription
                }
            }
        }
    }

    func receive() {
        guard let live, let offer, job == nil else { return }
        let panel = NSOpenPanel()
        panel.message = "Save \(offer.name) in"
        panel.prompt = "Save Here"
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.directoryURL = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
        guard panel.runModal() == .OK, let folder = panel.url, self.live?.epoch == live.epoch else { return }
        do {
            let job = try FileJob.receive(offerJSON: offer.json, into: folder)
            self.offer = nil
            start(job, host: live.host)
        } catch { message = error.localizedDescription }
    }

    func cancel() {
        guard let job else { return }
        progress?.stop()
        if !running {
            let live = self.live
            Task.detached(priority: .utility) {
                if let live { live.peer.cancel(job, epoch: live.epoch) } else { job.cancel(nil, epoch: 0) }
            }
            drop()
            message = "Cancelled the transfer."
        }
    }

    private func start(_ job: FileJob, host: String) {
        self.job = job
        self.host = host
        shown = Shown(name: job.name, sending: job.sending)
        run(job)
    }

    private func run(_ job: FileJob) {
        guard let live else { return }
        let progress = FileJobProgress()
        self.progress = progress
        running = true
        shown?.paused = false
        ticker?.invalidate()
        ticker = Timer.scheduledTimer(withTimeInterval: 0.2, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { if let self, self.running { self.shown?.progress = progress.snapshot } }
        }
        Task.detached(priority: .utility) {
            let outcome = live.peer.run(job, epoch: live.epoch, progress: progress)
            await MainActor.run { self.finished(job, outcome) }
        }
    }

    private func finished(_ job: FileJob, _ outcome: FileJob.Outcome) {
        guard job === self.job else { return }
        running = false
        ticker?.invalidate()
        ticker = nil
        switch outcome {
        case .interrupted where keep || live != nil:
            shown?.paused = true
            // The new stream may already be up.
            if let live, live.host == host { run(job) }
        case .interrupted:
            drop()
            message = "The connection dropped, so the transfer ended."
        case .finished:
            let name = job.name
            message = job.sending ? "Sent \(name) to the host." : "Saved \(name)."
            drop()
        case .failed(let why):
            drop()
            message = why
        }
    }

    private func drop() {
        if let job, !running { Task.detached(priority: .utility) { job.cancel(nil, epoch: 0) } }
        job = nil
        progress = nil
        host = nil
        shown = nil
    }
}

/// What the host offers, for the panel.
struct FileOfferSummary: Equatable, Sendable {
    let json: String
    let name: String
    let size: UInt64
    let folder: Bool

    init(json: String) throws {
        let value = try JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any]
        let manifest = value?["manifest"] as? [String: Any]
        let contents = manifest?["contents"] as? [String: Any]
        guard let name = manifest?["name"] as? String, let contents else { throw FileJobFailure.invalid }
        self.json = json
        self.name = name
        if let file = contents["File"] as? [String: Any] {
            folder = false
            size = (file["size"] as? NSNumber)?.uint64Value ?? 0
        } else {
            folder = true
            let entries = contents["Folder"] as? [[String: Any]] ?? []
            size = entries.reduce(0) { total, entry in
                let file = (entry["kind"] as? [String: Any])?["File"] as? [String: Any]
                return total + ((file?["size"] as? NSNumber)?.uint64Value ?? 0)
            }
        }
    }
}

/// The Files part of the session panel.
struct ViewerFilesSection: View {
    @ObservedObject var files: ViewerFileTransfers

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Files").font(.headline)
            if files.canSend || files.canReceive {
                HStack {
                    if files.canSend { Button("Send a file or folder…") { files.choose() }.disabled(files.busy) }
                    if files.canReceive { Button("Check for the host's file") { files.checkOffer() }.disabled(files.checking) }
                }.buttonStyle(ChromeButton())
                if let offer = files.offer {
                    HStack {
                        Text(verbatim: "\(offer.name)\(offer.folder ? " (folder)" : ""), \(Self.bytes(offer.size))")
                        Button("Save it…") { files.receive() }.buttonStyle(ChromeButton(prominent: true)).disabled(files.busy)
                    }
                }
                if let shown = files.shown {
                    HStack {
                        VStack(alignment: .leading, spacing: 4) {
                            Text(verbatim: Self.describe(shown)).font(.caption)
                            if !shown.progress.waiting, !shown.paused, shown.progress.total > 0 {
                                ProgressView(value: Double(shown.progress.done), total: Double(shown.progress.total))
                            }
                        }
                        Button("Cancel") { files.cancel() }.buttonStyle(ChromeButton())
                    }
                }
                if let message = files.message { Text(message).font(.caption).foregroundStyle(Chrome.muted) }
                if files.canSend { Text("Or drop a file or folder on the stream.").font(.caption).foregroundStyle(Chrome.muted) }
            } else {
                Text("This Mac can't transfer files with this host.").foregroundStyle(Chrome.muted)
            }
        }
    }

    static func describe(_ shown: ViewerFileTransfers.Shown) -> String {
        if shown.paused { return "\(shown.name) is paused: the connection dropped. It goes on when the viewer reconnects." }
        if shown.progress.waiting { return "Waiting for the host to accept \(shown.name)…" }
        return "\(shown.sending ? "Sending" : "Receiving") \(shown.name): \(bytes(shown.progress.done)) of \(bytes(shown.progress.total))"
    }

    static func bytes(_ count: UInt64) -> String { ByteCountFormatter.string(fromByteCount: Int64(clamping: count), countStyle: .file) }
}
