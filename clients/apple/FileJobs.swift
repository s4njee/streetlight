import Foundation
import StreetlightCore

/// What a running file job reports, and the switch that stops it. The core calls `update` on the
/// job's own thread; the app reads `snapshot` from anywhere.
final class FileJobProgress: @unchecked Sendable {
    struct Snapshot: Equatable, Sendable { var waiting = false; var done: UInt64 = 0; var total: UInt64 = 0 }
    private let lock = NSLock()
    private var current = Snapshot()
    private var stopped = false

    var snapshot: Snapshot { lock.withLock { current } }
    var wasStopped: Bool { lock.withLock { stopped } }
    func stop() { lock.withLock { stopped = true } }

    fileprivate func update(stage: UInt8, done: UInt64, total: UInt64) -> Bool {
        lock.withLock {
            current = .init(waiting: stage == 1, done: done, total: total)
            return !stopped
        }
    }
}

private let fileJobProgress: sl_file_progress_cb = { context, stage, done, total in
    guard let context else { return false }
    return Unmanaged<FileJobProgress>.fromOpaque(context).takeUnretainedValue().update(stage: stage, done: done, total: total)
}

/// One file or folder moving between this device and the host (DESK-4). It outlives its
/// connection: when the connection drops, `run` says so, and running it again on the next stream
/// with the same host carries on from the last chunk. Only one `run` at a time.
final class FileJob: @unchecked Sendable {
    enum Outcome: Equatable, Sendable {
        case finished, interrupted
        case failed(String)
    }

    private let job: OpaquePointer
    let name: String
    let total: UInt64
    let sending: Bool

    private init(_ job: OpaquePointer, sending: Bool) {
        self.job = job
        self.sending = sending
        name = sl_file_job_name(job).map { text in defer { sl_string_free(text) }; return String(cString: text) } ?? ""
        total = sl_file_job_total(job)
    }

    deinit { sl_file_job_free(job) }

    /// Sends the file or folder at `url`, which must stay in place until the job ends.
    static func send(_ url: URL) throws -> FileJob {
        var error: UnsafeMutablePointer<CChar>?
        guard let job = sl_file_job_send(url.path, &error) else { throw FileJobFailure(taking: error) }
        return FileJob(job, sending: true)
    }

    /// Receives the host's offer, as `sl_file_offered_json` gave it, into `directory`. Nothing
    /// appears there until the whole item has arrived.
    static func receive(offerJSON: String, into directory: URL) throws -> FileJob {
        var error: UnsafeMutablePointer<CChar>?
        guard let job = sl_file_job_receive(offerJSON, directory.path, &error) else { throw FileJobFailure(taking: error) }
        return FileJob(job, sending: false)
    }

    /// Runs or resumes the job on the stream with `epoch`, blocking until it ends or the
    /// connection drops.
    func run(_ client: OpaquePointer, epoch: UInt64, progress: FileJobProgress) -> Outcome {
        var error: UnsafeMutablePointer<CChar>?
        let context = Unmanaged.passUnretained(progress).toOpaque()
        let outcome = withExtendedLifetime(progress) { sl_file_job_run(job, client, epoch, fileJobProgress, context, &error) }
        switch outcome {
        case 0: return .finished
        case 2: sl_string_free(error); return .interrupted
        default:
            let failure = FileJobFailure(taking: error)
            return .failed(progress.wasStopped ? "Cancelled the transfer." : failure.errorDescription ?? "")
        }
    }

    /// Ends a job that isn't running, on the host too while `client`'s stream `epoch` is live.
    func cancel(_ client: OpaquePointer?, epoch: UInt64) { sl_file_job_cancel(job, client, epoch) }

    /// The host's offered item, as JSON for `receive`, or nil when it offers none.
    static func offered(_ client: OpaquePointer, epoch: UInt64) throws -> String? {
        var error: UnsafeMutablePointer<CChar>?
        guard let json = sl_file_offered_json(client, epoch, &error) else {
            if error == nil { return nil }
            throw FileJobFailure(taking: error)
        }
        defer { sl_string_free(json) }
        let text = String(cString: json)
        return text == "null" ? nil : text
    }
}

/// Why a file transfer didn't happen, in words.
struct FileJobFailure: LocalizedError {
    let errorDescription: String?
    static let invalid = FileJobFailure(described: "The host's offer couldn't be read.")

    private init(described: String) { errorDescription = described }

    init(taking error: UnsafeMutablePointer<CChar>?) {
        let text = error.map { String(cString: $0) } ?? ""
        sl_string_free(error)
        errorDescription = Self.describe(text)
    }

    static func describe(_ text: String) -> String {
        let known = [
            ("ApprovalTimedOut", "The host didn't accept the item in time."),
            ("DestinationExists", "Something with that name is already there. Nothing was replaced."),
            ("OfferChanged", "The host offers something else now. Check again."),
            ("SourceChanged", "The item changed while it was being sent."),
            ("Busy", "The host is busy with another transfer."),
            ("TooLarge", "That's too large: 16 GiB and 256 items at most."),
            ("InvalidManifest", "That name or folder can't be sent."),
            ("Denied", "This device may not transfer files that way."),
            ("NotFound", "The host no longer has that transfer."),
            ("Cancelled", "Cancelled the transfer."),
            ("Io", "An item couldn't be read or written."),
        ]
        return known.first { text.contains($0.0) }?.1 ?? (text.isEmpty ? "The transfer did not complete." : text)
    }
}
