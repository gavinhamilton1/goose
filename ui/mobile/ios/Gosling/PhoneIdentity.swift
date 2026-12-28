import CryptoKit
import Foundation
import Security

/// This phone's identity. The private key is created in the Secure Enclave and
/// can't leave it.
final class PhoneIdentity: PhoneKey {
  private enum Key {
    case hardware(SecureEnclave.P256.Signing.PrivateKey)
    #if targetEnvironment(simulator)
      case software(P256.Signing.PrivateKey)
    #endif
  }

  struct NoSecureHardware: LocalizedError {
    var errorDescription: String? { "This device can't store keys in secure hardware." }
  }

  private let key: Key

  init() throws {
    if SecureEnclave.isAvailable {
      if let saved = try Keychain.read("identity") {
        key = .hardware(try .init(dataRepresentation: saved))
      } else {
        var error: Unmanaged<CFError>?
        guard
          let access = SecAccessControlCreateWithFlags(
            nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, .privateKeyUsage, &error)
        else { throw error!.takeRetainedValue() }
        let created = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access)
        try Keychain.save(created.dataRepresentation, as: "identity")
        key = .hardware(created)
      }
      return
    }
    #if targetEnvironment(simulator)
      if let saved = try Keychain.read("simulator-identity") {
        key = .software(try .init(rawRepresentation: saved))
      } else {
        let created = P256.Signing.PrivateKey()
        try Keychain.save(created.rawRepresentation, as: "simulator-identity")
        key = .software(created)
      }
    #else
      throw NoSecureHardware()
    #endif
  }

  func publicKey() -> Data {
    switch key {
    case .hardware(let key): key.publicKey.x963Representation
    #if targetEnvironment(simulator)
      case .software(let key): key.publicKey.x963Representation
    #endif
    }
  }

  func sign(message: Data) throws -> Data {
    do {
      switch key {
      case .hardware(let key): return try key.signature(for: message).derRepresentation
      #if targetEnvironment(simulator)
        case .software(let key): return try key.signature(for: message).derRepresentation
      #endif
      }
    } catch {
      throw GoslingError.Failed(message: "This phone's key couldn't be used. Is it unlocked?")
    }
  }

  static func relaySeed() throws -> Data {
    if let saved = try Keychain.read("relay-seed") { return saved }
    let seed = SymmetricKey(size: .bits256).withUnsafeBytes { Data($0) }
    try Keychain.save(seed, as: "relay-seed")
    return seed
  }
}

/// Items stay on this device: they are left out of backups and iCloud.
enum Keychain {
  struct Failure: LocalizedError {
    let status: OSStatus
    var errorDescription: String? {
      let reason = SecCopyErrorMessageString(status, nil) as String? ?? "\(status)"
      return "The keychain couldn't be used: \(reason)"
    }
  }

  private static func query(_ name: String) -> [CFString: Any] {
    [
      kSecClass: kSecClassGenericPassword,
      kSecAttrService: "gosling",
      kSecAttrAccount: name,
    ]
  }

  static func read(_ name: String) throws -> Data? {
    var item: CFTypeRef?
    let wanted = query(name).merging([kSecReturnData: true]) { $1 }
    let status = SecItemCopyMatching(wanted as CFDictionary, &item)
    if status == errSecItemNotFound { return nil }
    guard status == errSecSuccess else { throw Failure(status: status) }
    return item as? Data
  }

  static func save(_ data: Data, as name: String) throws {
    let item = query(name).merging([
      kSecValueData: data,
      kSecAttrAccessible: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
    ]) { $1 }
    let status = SecItemAdd(item as CFDictionary, nil)
    guard status == errSecSuccess else { throw Failure(status: status) }
  }
}
