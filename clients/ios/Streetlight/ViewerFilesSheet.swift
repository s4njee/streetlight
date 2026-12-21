import SwiftUI
import UniformTypeIdentifiers

/// The transfer itself belongs to the model's `files`, so it goes on when this sheet closes and
/// through a dropout (DESK-4). The sheet checks the desktop's offer and saves a download to Files.
struct ViewerFilesSheet: View {
    @ObservedObject var model: ViewerModel
    @ObservedObject var files: ViewerFileTransfers
    let dismiss: () -> Void
    @State private var picker = false
    @State private var pickingSource = true
    @State private var offer: ViewerFileOffer?
    @State private var staged: ViewerStagedFile?
    @State private var saveName = ""
    @State private var nameCollision = false
    @State private var status: String?
    @State private var run: ViewerFileRun?
    @State private var direction: ViewerFileDirection?
    @State private var job: Task<Void, Never>?
    @State private var progress = ViewerFileRun.Progress(waiting: false, done: 0, total: 0)

    var body: some View {
        NavigationStack {
            List {
                if model.canSendFiles { sendSection }
                if model.canReceiveFiles { receiveSection }
                if !model.canSendFiles && !model.canReceiveFiles { Text("File access is no longer available.") }
                if job != nil || files.shown != nil { progressSection }
                if let status = status ?? files.message { Text(status).accessibilityIdentifier("fileTransferStatus") }
            }
            .navigationTitle("Files")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { Button("Done", action: dismiss) }
            .fileImporter(isPresented: $picker, allowedContentTypes: pickerTypes, onCompletion: handlePicked)
        }
        .task(id: job == nil) {
            while !Task.isCancelled, let run {
                progress = run.progress
                do { try await Task.sleep(for: .milliseconds(150)) } catch { return }
            }
        }
        .onAppear { takeReceived(files.received) }
        .onChange(of: files.received?.url) { _, _ in takeReceived(files.received) }
        .onChange(of: model.canReceiveFiles) { _, allowed in
            if !allowed { if direction == .receive { run?.cancel() }; discard() }
        }
        .onChange(of: model.canSendFiles) { _, allowed in
            if !allowed && direction == .send { run?.cancel() }
        }
        .onDisappear { run?.cancel(); job?.cancel(); offer = nil }
    }

    private var sendSection: some View {
        Section("Send to desktop") {
            Button("Choose file or folder", systemImage: "folder") { choose(source: true) }
                .accessibilityIdentifier("chooseSendFile")
            #if DEBUG && targetEnvironment(simulator)
            if labEnabled {
                Button("Use lab source") {
                    send(FileManager.default.temporaryDirectory.appendingPathComponent("streetlight-lab-send"))
                }
                .accessibilityIdentifier("labSendFile")
            }
            #endif
        }
        .disabled(job != nil || files.busy)
    }

    private var receiveSection: some View {
        Section("Receive from desktop") {
            if let staged {
                Text(staged.name).lineLimit(2)
                TextField("Save as", text: $saveName).textInputAutocapitalization(.never).autocorrectionDisabled()
                    .accessibilityIdentifier("saveFileName")
                if nameCollision {
                    Button("Use a copy name") {
                        var suggestion = "Copy of \(saveName)"
                        if suggestion.utf8.count > 255 {
                            suggestion = "Copy of "
                            for character in saveName {
                                if suggestion.utf8.count + String(character).utf8.count > 255 { break }
                                suggestion.append(character)
                            }
                        }
                        saveName = suggestion.trimmingCharacters(in: .whitespacesAndNewlines.union(.init(charactersIn: ".")))
                        nameCollision = false
                        status = nil
                    }
                    .accessibilityIdentifier("useFileCopyName")
                }
                Button("Save to Files", systemImage: "square.and.arrow.down") { choose(source: false) }
                    .disabled(saveName.isEmpty).accessibilityIdentifier("chooseSaveFolder")
                #if DEBUG && targetEnvironment(simulator)
                if labEnabled {
                    Button("Use lab destination") {
                        save(FileManager.default.temporaryDirectory.appendingPathComponent("streetlight-lab-save"))
                    }
                    .accessibilityIdentifier("labSaveFile")
                }
                #endif
                Button("Discard download", role: .destructive) { discard() }
            } else if let offer {
                LabeledContent(offer.isFolder ? "Folder" : "File", value: offer.name)
                Text(byteCount(offer.size)).foregroundStyle(.secondary)
                Button("Receive offered item", systemImage: "arrow.down.circle") { receive(offer) }
                    .accessibilityIdentifier("receiveOfferedFile")
                Button("Check again", action: checkOffer)
            } else {
                Button("Check for offered item", systemImage: "arrow.clockwise", action: checkOffer)
                    .accessibilityIdentifier("checkFileOffer")
            }
        }
        .disabled(job != nil || files.busy)
    }

    private var progressSection: some View {
        Section {
            if let shown = files.shown, job == nil {
                if shown.paused {
                    Text("\(shown.name) is paused: the connection dropped. It goes on when the viewer reconnects.")
                } else if shown.progress.waiting { ProgressView("Waiting for desktop approval") }
                else if shown.progress.total > 0 {
                    ProgressView(value: Double(shown.progress.done), total: Double(shown.progress.total)) {
                        Text("\(shown.name): \(byteCount(shown.progress.done))")
                    }
                } else { ProgressView("Working with Files") }
                Button("Cancel transfer", role: .destructive) { files.cancel() }
                    .accessibilityIdentifier("cancelFileTransfer")
            } else {
                if progress.total > 0 {
                    ProgressView(value: Double(progress.done), total: Double(progress.total)) {
                        Text(byteCount(progress.done))
                    }
                } else { ProgressView("Working with Files") }
                Button("Cancel", role: .destructive) { run?.cancel() }
            }
        }
    }

    private var pickerTypes: [UTType] { pickingSource ? [.item, .folder] : [.folder] }

    private func handlePicked(_ result: Result<URL, Error>) {
        switch result {
        case let .success(url):
            if pickingSource { send(url) } else { save(url) }
        case .failure: status = ViewerFileError.provider.localizedDescription
        }
    }

    private func byteCount(_ bytes: UInt64) -> String {
        ByteCountFormatter.string(fromByteCount: Int64(clamping: bytes), countStyle: .file)
    }

    #if DEBUG && targetEnvironment(simulator)
    private var labEnabled: Bool { ProcessInfo.processInfo.arguments.contains("--test-file-lab") }
    #endif

    private func discard() { staged = nil; offer = nil; saveName = ""; nameCollision = false; files.discardReceived() }

    /// A download the model finished, perhaps while this sheet was closed.
    private func takeReceived(_ file: ViewerStagedFile?) {
        guard let file, staged?.url != file.url else { return }
        staged = file
        saveName = file.name
        offer = nil
    }

    private func choose(source: Bool) {
        pickingSource = source
        picker = true
    }

    private func checkOffer() {
        perform(.receive, work: { session, _ in try session.peer.offeredFile(epoch: session.epoch) }) { result in
            offer = result
            if result == nil { status = "The desktop has not offered an item." }
        }
    }

    private func send(_ url: URL) {
        status = nil
        files.send(url)
    }

    private func receive(_ confirmed: ViewerFileOffer) {
        status = nil
        offer = nil
        files.receive(confirmed)
    }

    private func save(_ url: URL) {
        guard let staged else { return }
        let name = saveName == staged.name ? nil : saveName
        perform(.receive, work: { _, run in try ViewerFileIO.save(staged, in: url, name: name, run: run) }) { _ in
            discard()
            status = "Saved to Files."
        }
    }

    private func perform<Value: Sendable>(_ direction: ViewerFileDirection,
            work: @escaping @Sendable (ViewerFileSession, ViewerFileRun) throws -> Value,
            completion: @escaping @MainActor (Value) -> Void) {
        guard job == nil, let session = model.fileSession(), session.allows(direction) else {
            status = ViewerFileError.unavailable.localizedDescription
            return
        }
        let current = session.run(direction)
        run = current
        self.direction = direction
        progress = current.progress
        status = nil
        job = Task {
            let result: Result<Value, Error> = await withCheckedContinuation { continuation in
                DispatchQueue.global(qos: .utility).async {
                    let result = Result { try work(session, current) }
                    continuation.resume(returning: result)
                }
            }
            defer { job = nil; run = nil; self.direction = nil }
            guard !Task.isCancelled else { return }
            guard session.allows(direction) else {
                status = ViewerFileError.denied.localizedDescription
                return
            }
            if current.wasCancelled { status = ViewerFileError.cancelled.localizedDescription; return }
            switch result {
            case let .success(value): completion(value)
            case let .failure(error):
                let issue = (error as? ViewerFileError) ?? .failed
                nameCollision = issue == .collision && staged != nil
                status = issue.localizedDescription
            }
        }
    }
}
