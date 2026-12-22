import Foundation
import SwiftUI

/// A recording of the stream on this device (DESK-15), as the core reports it: the host's video
/// and sound saved as they arrive, in Matroska files.
struct RecordingStatus: Decodable, Equatable {
    let seconds: Double
    let bytes: Int64
    /// The files so far, the one being written last; another starts when the stream changes size
    let files: [String]
    /// Why it stopped saving, such as a full disk; the files so far stay
    let error: String?

    static let starting = RecordingStatus(seconds: 0, bytes: 0, files: [], error: nil)

    /// The red mark's text: "● REC 1:05"
    var mark: String {
        let s = Int(seconds)
        return String(format: "● REC %d:%02d", s / 60, s % 60)
    }

    /// What it saved, in words.
    var saved: String {
        let names = files.map { ($0 as NSString).lastPathComponent }
        let what = names.isEmpty ? "Nothing was recorded: no keyframe came."
            : names.count == 1 ? "Saved \(names[0])." : "Saved \(names.count) files, the first \(names[0])."
        return error.map { "Recording stopped: \($0). \(what)" } ?? what
    }

    /// "Streetlight <host> 2026-12-21 18.30.12.mkv"
    static func fileName(host: String, at date: Date = Date()) -> String {
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US_POSIX")
        format.dateFormat = "yyyy-MM-dd HH.mm.ss"
        let host = String(host.map { $0 == "/" || $0 == ":" ? "-" : $0 })
        return "Streetlight \(host) \(format.string(from: date)).mkv"
    }
}

/// The red mark over the stream while it records.
struct RecordingMark: View {
    let status: RecordingStatus

    var body: some View {
        Text(status.mark)
            .font(.system(size: 12, weight: .bold).monospacedDigit())
            .foregroundStyle(.white)
            .padding(.horizontal, 8).padding(.vertical, 4)
            .background(Color(red: 0.78, green: 0.16, blue: 0.16), in: RoundedRectangle(cornerRadius: 5))
            .padding(10)
            .allowsHitTesting(false)
            .accessibilityLabel("Recording, \(Int(status.seconds)) seconds")
    }
}
