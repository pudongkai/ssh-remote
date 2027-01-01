import Foundation
import Security

/// Private keys and passwords, in the Keychain of this device.
final class Secrets {
    enum Kind: String, CaseIterable {
        case privateKey, password
    }

    private let service: String

    init(service: String = "com.sshr.ios.secrets") {
        self.service = service
    }

    /// Returns whether the secret is stored.
    func save(_ hostId: String, _ kind: Kind, _ secret: String) -> Bool {
        log.info("replace \(kind.rawValue, privacy: .public) of host \(hostId, privacy: .public)")
        let item = query(hostId, kind)
        let value: [CFString: Any] = [
            kSecValueData: Data(secret.utf8),
            kSecAttrAccessible: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]
        var status = SecItemUpdate(item as CFDictionary, value as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(item.merging(value) { $1 } as CFDictionary, nil)
        }
        if status != errSecSuccess { log.error("cannot store the \(kind.rawValue, privacy: .public): \(status)") }
        return status == errSecSuccess
    }

    func has(_ hostId: String, _ kind: Kind) -> Bool {
        SecItemCopyMatching(query(hostId, kind) as CFDictionary, nil) == errSecSuccess
    }

    func load(_ hostId: String, _ kind: Kind) -> String? {
        var item = query(hostId, kind)
        item[kSecReturnData] = true
        var result: CFTypeRef?
        let status = SecItemCopyMatching(item as CFDictionary, &result)
        guard status == errSecSuccess, let data = result as? Data else {
            log.error("cannot read the \(kind.rawValue, privacy: .public) of host \(hostId, privacy: .public): \(status)")
            return nil
        }
        return String(decoding: data, as: UTF8.self)
    }

    func remove(_ hostId: String) {
        log.info("remove secrets of host \(hostId, privacy: .public)")
        for kind in Kind.allCases { SecItemDelete(query(hostId, kind) as CFDictionary) }
    }

    /// The Keychain survives when the app is deleted.
    func removeAll() {
        let status = SecItemDelete([kSecClass: kSecClassGenericPassword, kSecAttrService: service] as CFDictionary)
        log.info("remove all secrets: \(status)")
    }

    private func query(_ hostId: String, _ kind: Kind) -> [CFString: Any] {
        [kSecClass: kSecClassGenericPassword, kSecAttrService: service, kSecAttrAccount: "\(hostId)/\(kind.rawValue)"]
    }
}
