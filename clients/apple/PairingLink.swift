import Foundation
import StreetlightCore

/// A host's QR code or link, which pairs without a PIN (TRUST-2).
struct PairingLink: Identifiable {
    let text: String
    /// What the link says the host is called. Whoever made the link chose it.
    let name: String
    let address: String
    var id: String { text }

    static func isLink(_ text: String) -> Bool {
        text.trimmingCharacters(in: .whitespacesAndNewlines).lowercased().hasPrefix("streetlight:")
    }

    /// Only for showing; the core checks the link as it uses it.
    init?(_ text: String) {
        guard Self.isLink(text), let parts = URLComponents(string: text.trimmingCharacters(in: .whitespacesAndNewlines)),
              let address = parts.queryItems?.first(where: { $0.name == "a" })?.value else { return nil }
        self.text = text
        self.address = String(address.prefix(80))
        let name = parts.queryItems?.first { $0.name == "n" }?.value ?? ""
        self.name = name.isEmpty ? self.address : String(name.prefix(40))
    }

    struct Accepted: Decodable { let address, fingerprint: String }

    /// Pairs, and returns where to connect. Blocks for as long as that takes.
    static func accept(_ link: String, name: String, directory: String) throws -> Accepted {
        var failure: UnsafeMutablePointer<CChar>?
        let json = take(sl_accept_invitation(link, name, directory, &failure))
        let reason = take(failure)
        guard let json else { throw Failure(errorDescription: reason ?? "The pairing link could not be used.") }
        return try JSONDecoder().decode(Accepted.self, from: Data(json.utf8))
    }

    private struct Failure: LocalizedError { let errorDescription: String? }

    private static func take(_ pointer: UnsafeMutablePointer<CChar>?) -> String? {
        guard let pointer else { return nil }
        defer { sl_string_free(pointer) }
        return String(cString: pointer)
    }
}
