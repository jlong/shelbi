import CryptoKit
import Foundation
import Security

/// The phone's keys, for the core (`PhoneKeys`).
///
/// On an iPhone each key is made in the Secure Enclave: its private half is
/// created there and never leaves it. What the Keychain keeps is CryptoKit's
/// `dataRepresentation`, a blob only this device's enclave can use, stored
/// "this device only" so it isn't backed up or moved to another phone. The
/// core asks for one thing, a signature over the data it gives.
///
/// The Simulator has no Secure Enclave, so a Simulator build uses a software
/// P-256 key in the Simulator's Keychain instead, and says so
/// (`hardwareBacked` is false). No device build can take that path.
final class EnclaveKeys: PhoneKeys, @unchecked Sendable {
    private let service = "dev.shelbi.remote.keys"

    func create(tag: String) throws -> String {
        let (blob, publicKey) = try makeKey()
        try store(blob, for: tag)
        return Self.opensshLine(publicKey.x963Representation)
    }

    func sign(tag: String, data: Data) throws -> Data {
        guard let blob = load(tag) else { throw KeyError.Failed(message: "This phone's key for that machine is gone") }
        do {
            #if targetEnvironment(simulator)
            let key = try P256.Signing.PrivateKey(rawRepresentation: blob)
            #else
            let key = try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: blob)
            #endif
            return try key.signature(for: data).rawRepresentation
        } catch {
            throw KeyError.Failed(message: "The Secure Enclave couldn't sign (\(error.localizedDescription))")
        }
    }

    func delete(tag: String) {
        SecItemDelete(query(tag) as CFDictionary)
    }

    func hardwareBacked() -> Bool {
        #if targetEnvironment(simulator)
        return false
        #else
        return SecureEnclave.isAvailable
        #endif
    }

    private func makeKey() throws -> (Data, P256.Signing.PublicKey) {
        #if targetEnvironment(simulator)
        let key = P256.Signing.PrivateKey()
        return (key.rawRepresentation, key.publicKey)
        #else
        guard SecureEnclave.isAvailable else {
            throw KeyError.Failed(message: "This phone has no Secure Enclave, so Shelbi Remote can't make a key it can't leave")
        }
        var error: Unmanaged<CFError>?
        guard let access = SecAccessControlCreateWithFlags(
            nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, [.privateKeyUsage], &error)
        else {
            throw KeyError.Failed(message: "The Secure Enclave's access rules couldn't be made")
        }
        do {
            let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access)
            return (key.dataRepresentation, key.publicKey)
        } catch {
            throw KeyError.Failed(message: "The Secure Enclave couldn't make a key (\(error.localizedDescription))")
        }
        #endif
    }

    private func query(_ tag: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: tag,
        ]
    }

    private func store(_ blob: Data, for tag: String) throws {
        delete(tag: tag)
        var item = query(tag)
        item[kSecValueData as String] = blob
        item[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let status = SecItemAdd(item as CFDictionary, nil)
        guard status == errSecSuccess else {
            throw KeyError.Failed(message: "The Keychain didn't keep the key (\(status))")
        }
    }

    private func load(_ tag: String) -> Data? {
        var q = query(tag)
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess else { return nil }
        return out as? Data
    }

    /// `ecdsa-sha2-nistp256 <base64>` from an uncompressed P-256 point.
    static func opensshLine(_ x963: Data) -> String {
        var blob = Data()
        func put(_ d: Data) {
            var n = UInt32(d.count).bigEndian
            blob.append(Data(bytes: &n, count: 4))
            blob.append(d)
        }
        put(Data("ecdsa-sha2-nistp256".utf8))
        put(Data("nistp256".utf8))
        put(x963)
        return "ecdsa-sha2-nistp256 " + blob.base64EncodedString()
    }
}
