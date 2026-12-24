import Foundation
import StreetlightCore

/// What a test of the network to a saved host found (REACH-4).
struct NetworkTest: Decodable {
    struct Advice: Decodable { let bitrate_kbps: Int; let text: String }
    let kbps: Int
    let at_least: Bool
    let loss_percent, rtt_ms: Double
    let vpn: Bool
    let advice: Advice

    /// In words, for the person.
    var summary: String {
        let loss = String(format: "%.1f", loss_percent)
        return "\(at_least ? "at least" : "about") \(kbps / 1000) Mbps, \(loss)% lost, \(Int(rtt_ms.rounded())) ms"
            + (vpn ? ", through a VPN" : "") + ". " + advice.text
    }

    /// Blocks for about four seconds.
    static func run(directory: String, fingerprint: String, name: String) -> Result<NetworkTest, Failure> {
        var failure: UnsafeMutablePointer<CChar>?
        let json = text(sl_test_network(directory, fingerprint, name, &failure))
        let reason = text(failure)
        guard let json else { return .failure(Failure(reason: reason ?? "The network could not be tested.")) }
        return Result { try JSONDecoder().decode(NetworkTest.self, from: Data(json.utf8)) }
            .mapError { Failure(reason: $0.localizedDescription) }
    }

    struct Failure: LocalizedError {
        let reason: String
        var errorDescription: String? { reason }
    }

    private static func text(_ pointer: UnsafeMutablePointer<CChar>?) -> String? {
        guard let pointer else { return nil }
        defer { sl_string_free(pointer) }
        return String(cString: pointer)
    }
}
