import Foundation
import StreetlightCore
import SwiftUI
import VideoToolbox

/// An allowlist for exported diagnostic fields. Identity, route, PIN, host
/// messages, and user content are not inputs to the report.
struct ViewerDiagnostics: Encodable, Identifiable {
    struct Picture: Encodable {
        let codec, color: String
        let width, height, fps, audioChannels: Int
    }
    struct Access: Encodable {
        let view, hostOffersControl, audio: Bool
    }
    struct Timing: Encodable {
        let firstPictureFromConnectMS, framesPresented: Int?
        let decoderErrors: Int
        let rttMS: Double?
        let framesLost: UInt64?
        let framesDeliveredForDecode: UInt64?
        let maxVideoDeliveryGapMS: Double?
    }

    let appVersion, build, osVersion, model, state: String
    let thermalState: String
    let hardwareH264, hardwareHEVC: Bool
    let picture: Picture?
    let access: Access?
    let timing: Timing?
    /// The core's latest events: places in the source and numbers, no text (UX-4)
    let events: [String]

    // SwiftUI's presentation identity is local UI state and not in the export.
    var id: String { text }

    var text: String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard let json = try? encoder.encode(self) else { return "Could not encode Streetlight diagnostics." }
        return String(decoding: json, as: UTF8.self)
    }

    @MainActor init(_ model: ViewerModel) {
        struct Core: Decodable { let events: [String] }
        events = (CoreClient.take(sl_support_json()).flatMap { try? JSONDecoder().decode(Core.self, from: Data($0.utf8)) })?.events ?? []
        let bundle = Bundle.main
        appVersion = bundle.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "Unknown"
        build = bundle.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "Unknown"
        osVersion = UIDevice.current.systemVersion
        var system = utsname()
        uname(&system)
        self.model = Mirror(reflecting: system.machine).children.compactMap { item -> Character? in
            if let byte = item.value as? Int8, byte > 0 { return Character(UnicodeScalar(UInt8(byte))) }
            return nil
        }.reduce(into: "") { $0.append($1) }
        hardwareH264 = VTIsHardwareDecodeSupported(kCMVideoCodecType_H264)
        hardwareHEVC = VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC)
        thermalState = switch ProcessInfo.processInfo.thermalState {
        case .nominal: "nominal"
        case .fair: "fair"
        case .serious: "serious"
        case .critical: "critical"
        @unknown default: "unknown"
        }
        switch model.phase {
        case .hosts: state = model.issue == nil ? "idle" : "connection issue"
        case .connecting: state = "connecting"
        case .pairing: state = "waiting for host approval"
        case .starting: state = "starting video"
        case .busy: state = "another viewer has the desktop"
        case .asking: state = "asking to watch"
        case .viewing: state = "view only"
        case .reconnecting: state = "reconnecting"
        }
        picture = model.format.map {
            Picture(codec: $0.codec, color: $0.color, width: $0.width, height: $0.height,
                    fps: $0.fps, audioChannels: $0.audio_channels)
        }
        access = model.grant.map { Access(view: $0.view, hostOffersControl: $0.control, audio: $0.audio) }
        timing = model.phase == .viewing ? Timing(firstPictureFromConnectMS: model.firstFrameMS,
            framesPresented: model.presented, decoderErrors: model.decodeErrors,
            rttMS: model.network?.rtt_ms, framesLost: model.network?.frames_lost,
            framesDeliveredForDecode: model.network?.video_frames_delivered,
            maxVideoDeliveryGapMS: model.network?.max_video_gap_ms) : nil
    }
}

struct DiagnosticsPreview: View {
    @Environment(\.dismiss) private var dismiss
    let report: ViewerDiagnostics

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Text("Review what will be shared. Network addresses, PINs, and desktop content are not included.")
                    Text(report.text)
                        .font(.system(.footnote, design: .monospaced))
                        .textSelection(.enabled)
                        .accessibilityIdentifier("diagnosticText")
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
            }
            .navigationTitle("Diagnostics preview")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Done") { dismiss() } }
                ToolbarItem(placement: .primaryAction) {
                    ShareLink(item: report.text) { Label("Share report", systemImage: "square.and.arrow.up") }
                }
            }
        }
    }
}
