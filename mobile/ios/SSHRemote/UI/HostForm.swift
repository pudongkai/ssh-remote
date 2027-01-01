import Foundation

/// What is being entered about a host.
final class HostForm: ObservableObject {
    private let hosts: HostStore
    private let saveSecret: (_ hostId: String, _ kind: Secrets.Kind, _ secret: String) -> Bool
    private let hasPassword: Bool
    private let generateKey: () -> KeyPair?
    private let id: String

    @Published private var saved: Host?
    /// Created here and not saved yet.
    @Published private var newKey: KeyPair?

    @Published var name: String
    @Published var address: String
    @Published var port: String
    @Published var user: String
    @Published var auth: AuthKind
    /// Empty keeps the stored one.
    @Published var password = ""
    @Published private(set) var saveFailed = false

    init(
        initial: Host?, hosts: HostStore, hasPassword: Bool, generateKey: @escaping () -> KeyPair?,
        saveSecret: @escaping (String, Secrets.Kind, String) -> Bool
    ) {
        self.hosts = hosts
        self.hasPassword = hasPassword
        self.generateKey = generateKey
        self.saveSecret = saveSecret
        id = initial?.id ?? UUID().uuidString
        saved = initial
        name = initial?.name ?? ""
        address = initial?.address ?? ""
        port = "\(initial?.port ?? Host.defaultPort)"
        user = initial?.user ?? ""
        auth = initial?.auth ?? .key
        newKey = initial?.publicKey == nil ? generateKey() : nil
    }

    var publicKey: String { newKey?.publicKey ?? saved?.publicKey ?? "" }

    /// Fingerprint of the host as it is entered now; another address is another host.
    var fingerprint: String? {
        guard let saved, saved.address == trimmed(address), saved.port == portNumber else { return nil }
        return saved.fingerprint
    }

    private var portNumber: Int? { Int(trimmed(port)).flatMap { (1...65535).contains($0) ? $0 : nil } }

    /// What is missing or wrong.
    var problem: String? {
        let address = trimmed(address)
        if address.isEmpty || address.contains(where: { $0.isWhitespace || $0 == "@" }) { return "请填写电脑的地址" }
        if portNumber == nil { return "端口应是 1 到 65535 之间的数字" }
        if trimmed(user).isEmpty { return "请填写用户名" }
        if auth == .password && password.isEmpty && !hasPassword { return "请填写密码" }
        if auth == .key && publicKey.isEmpty { return "生成密钥失败，请点“重新生成”" }
        return nil
    }

    func replaceKey() { newKey = generateKey() }

    func forgetFingerprint() {
        guard var host = saved else { return }
        host.fingerprint = nil
        hosts.save(host)
        saved = host
    }

    /// To be called when `problem` is `nil`. Returns whether everything is stored.
    func save() -> Bool {
        guard let port = portNumber else { return false }
        saveFailed = false
        if let newKey, !saveSecret(id, .privateKey, newKey.privateKeyPem) { saveFailed = true }
        if auth == .password, !password.isEmpty, !saveSecret(id, .password, password) { saveFailed = true }
        if saveFailed { return false }
        let host = Host(
            id: id, name: trimmed(name), address: trimmed(address), port: port, user: trimmed(user), auth: auth,
            publicKey: publicKey, fingerprint: fingerprint)
        hosts.save(host)
        saved = host
        newKey = nil
        return true
    }

    private func trimmed(_ text: String) -> String { text.trimmingCharacters(in: .whitespacesAndNewlines) }
}
