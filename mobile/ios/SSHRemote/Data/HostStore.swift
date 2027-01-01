import Foundation

/// The list of hosts.
final class HostStore: ObservableObject {
    private static let key = "hosts"
    /// Keeps a list that this version does not understand, before it is replaced.
    private static let unreadableKey = "unreadable_hosts"

    private let store: KeyValue
    @Published private(set) var hosts: [Host]

    init(_ store: KeyValue) {
        self.store = store
        hosts = []
        guard let text = store.get(Self.key) else { return }
        do {
            hosts = try JSONDecoder().decode([Host].self, from: Data(text.utf8))
        } catch {
            log.error("cannot read the hosts: \(error, privacy: .public)")
            store.set(Self.unreadableKey, text)
        }
    }

    func find(_ id: String) -> Host? { hosts.first { $0.id == id } }

    /// Adds the host, or replaces the one with the same id.
    func save(_ host: Host) {
        let known = hosts.firstIndex { $0.id == host.id }
        log.info("save host \(host.id, privacy: .public), new \(known == nil), port \(host.port), \(host.auth.rawValue, privacy: .public)")
        var new = hosts
        if let known { new[known] = host } else { new.append(host) }
        change(new)
    }

    func setFingerprint(_ id: String, _ fingerprint: String) {
        guard var host = find(id) else { return }
        host.fingerprint = fingerprint
        save(host)
    }

    func remove(_ id: String) {
        log.info("remove host \(id, privacy: .public)")
        change(hosts.filter { $0.id != id })
    }

    private func change(_ new: [Host]) {
        hosts = new
        guard let data = try? JSONEncoder().encode(new) else { return }
        store.set(Self.key, String(decoding: data, as: UTF8.self))
    }
}
