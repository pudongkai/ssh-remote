import Foundation

enum AuthKind: String, Codable {
    case key, password
}

/// A Mac to connect to. The private key and the password are kept in `Secrets`.
struct Host: Codable, Equatable, Identifiable {
    static let defaultPort = 22

    let id: String
    var name: String
    var address: String
    var port: Int
    var user: String
    var auth: AuthKind
    /// One line for `~/.ssh/authorized_keys`; present once a key was created.
    var publicKey: String?
    /// Fingerprint of the host key the user confirmed.
    var fingerprint: String?

    var title: String { name.isEmpty ? address : name }
}
