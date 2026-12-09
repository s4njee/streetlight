import Foundation
import Network
import Combine
import dnssd

@MainActor
final class NearbyHosts: ObservableObject {
    struct Entry: Identifiable {
        let id: NWEndpoint
        let name, address: String
    }

    enum Status: Equatable { case idle, searching, browsing, denied, unavailable }
    @Published private(set) var entries: [Entry] = []
    @Published private(set) var status: Status = .idle
    private var browser: NWBrowser?
    private var resolutions: [NWEndpoint: NWConnection] = [:]
    private var results: [NWEndpoint: Entry] = [:]
    private var present: Set<NWEndpoint> = []
    private var generation = UUID()

    func start() {
        guard browser == nil else { return }
        status = .searching
        let token = generation
        let browser = NWBrowser(for: .bonjour(type: "_streetlight._udp", domain: nil), using: .udp)
        self.browser = browser
        browser.stateUpdateHandler = { [weak self] state in
            DispatchQueue.main.async {
                guard let self, self.generation == token else { return }
                switch state {
                case .ready: self.status = .browsing
                case .waiting(.dns(let code)), .failed(.dns(let code)):
                    // A browser can recover from waiting when Local Network is enabled in Settings.
                    if code == kDNSServiceErr_PolicyDenied { self.status = .denied }
                    else { self.status = .unavailable }
                case .waiting, .failed: self.status = .unavailable
                default: break
                }
            }
        }
        browser.browseResultsChangedHandler = { [weak self] found, _ in
            DispatchQueue.main.async {
                guard let self, self.generation == token else { return }
                self.update(Set(found.map(\.endpoint)), token: token)
            }
        }
        browser.start(queue: .main)
    }

    func stop() {
        generation = UUID()
        browser?.cancel()
        browser = nil
        for connection in resolutions.values { connection.cancel() }
        resolutions.removeAll()
        present.removeAll()
        results.removeAll()
        entries = []
        status = .idle
    }

    private func update(_ endpoints: Set<NWEndpoint>, token: UUID) {
        for endpoint in present.subtracting(endpoints) {
            resolutions.removeValue(forKey: endpoint)?.cancel()
            results.removeValue(forKey: endpoint)
        }
        present = endpoints
        publish()
        for endpoint in endpoints where resolutions[endpoint] == nil && results[endpoint] == nil {
            guard case let .service(name, _, _, _) = endpoint else { continue }
            let connection = NWConnection(to: endpoint, using: .udp)
            resolutions[endpoint] = connection
            connection.stateUpdateHandler = { [weak self, weak connection] state in
                DispatchQueue.main.async {
                    guard let self, self.generation == token, let connection,
                          self.resolutions[endpoint] === connection else { return }
                    switch state {
                    case .ready:
                        if case let .hostPort(host, port)? = connection.currentPath?.remoteEndpoint {
                            let hostText = "\(host)"
                            let route = hostText.contains(":") ? "[\(hostText)]:\(port.rawValue)" : "\(hostText):\(port.rawValue)"
                            self.results[endpoint] = Entry(id: endpoint, name: name, address: route)
                            self.publish()
                        }
                    case .failed, .cancelled: break
                    default: return
                    }
                    self.resolutions.removeValue(forKey: endpoint)?.cancel()
                }
            }
            connection.start(queue: .main)
        }
    }

    private func publish() {
        entries = results.values.sorted { ($0.name.lowercased(), $0.address) < ($1.name.lowercased(), $1.address) }
    }
}
