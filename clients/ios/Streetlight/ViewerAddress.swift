import Foundation
import Network

enum ViewerAddress {
    static let defaultPort = 47800

    static func normalize(_ text: String) -> String? {
        let address = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !address.isEmpty, address.utf8.count <= 255,
              !address.unicodeScalars.contains(where: {
                  CharacterSet.whitespacesAndNewlines.contains($0) || CharacterSet.controlCharacters.contains($0)
              }) else { return nil }
        if address.hasPrefix("[") {
            guard let end = address.firstIndex(of: "]") else { return nil }
            let host = String(address[address.index(after: address.startIndex)..<end])
            let tail = address[address.index(after: end)...]
            let port = tail.isEmpty ? defaultPort : tail.hasPrefix(":") ? parsePort(tail.dropFirst()) : nil
            guard validIPv6(host), let port else { return nil }
            return "[\(host)]:\(port)"
        }
        if validIPv6(address) { return "[\(address)]:\(defaultPort)" }
        let parts = address.split(separator: ":", omittingEmptySubsequences: false)
        guard let host = parts.first, parts.count <= 2,
              IPv4Address(String(host)) != nil || validDNS(host) else { return nil }
        guard let port = parts.count == 2 ? parsePort(parts[1]) : defaultPort else { return nil }
        return "\(host.lowercased()):\(port)"
    }

    private static func parsePort(_ value: Substring) -> Int? {
        guard !value.isEmpty, value.utf8.allSatisfy({ (48...57).contains($0) }),
              let port = Int(value), (1...65535).contains(port) else { return nil }
        return port
    }

    private static func validIPv6(_ text: String) -> Bool {
        let parts = text.split(separator: "%", omittingEmptySubsequences: false)
        guard let address = parts.first, IPv6Address(String(address)) != nil else { return false }
        if parts.count == 1 { return true }
        return parts.count == 2 && !parts[1].isEmpty && parts[1].utf8.allSatisfy {
            (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || $0 == 45 || $0 == 95 || $0 == 46
        }
    }

    private static func validDNS(_ name: Substring) -> Bool {
        let host = name.hasSuffix(".") ? name.dropLast() : name
        return !host.isEmpty && host.utf8.count <= 253 && host.split(separator: ".", omittingEmptySubsequences: false).allSatisfy { label in
            !label.isEmpty && label.utf8.count <= 63 && label.first != "-" && label.last != "-"
                && label.utf8.allSatisfy { (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || $0 == 45 }
        }
    }
}
