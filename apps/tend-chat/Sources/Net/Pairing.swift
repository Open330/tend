// Where the pairing lives: the dashboard address in defaults, the device
// token in the Keychain (this device only, never synced).
import Foundation
import Security

struct Pairing: Sendable, Equatable {
    let origin: URL
    let token: String

    private static let service = "dev.tend.chat.device"
    private static let originKey = "tendChat.origin"

    static func load() -> Pairing? {
        guard let text = UserDefaults.standard.string(forKey: originKey), let origin = URL(string: text) else { return nil }
        var query = baseQuery(origin)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &item) == errSecSuccess,
              let data = item as? Data, let token = String(data: data, encoding: .utf8) else { return nil }
        return Pairing(origin: origin, token: token)
    }

    func save() throws {
        Self.clear()
        var query = Self.baseQuery(origin)
        query[kSecValueData as String] = Data(token.utf8)
        query[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let status = SecItemAdd(query as CFDictionary, nil)
        guard status == errSecSuccess else { throw ChatError.transport("Keychain \(status)") }
        UserDefaults.standard.set(origin.absoluteString, forKey: Self.originKey)
    }

    static func clear() {
        if let text = UserDefaults.standard.string(forKey: originKey), let origin = URL(string: text) {
            SecItemDelete(baseQuery(origin) as CFDictionary)
        }
        UserDefaults.standard.removeObject(forKey: originKey)
    }

    private static func baseQuery(_ origin: URL) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: origin.absoluteString,
        ]
    }
}
