// Holds a P-256 key in this Mac's Secure Enclave. Prints the public key, then
// signs each hex line it is given.
import CryptoKit
import Foundation

func hex(_ data: Data) -> String { data.map { String(format: "%02x", $0) }.joined() }

guard SecureEnclave.isAvailable else { fatalError("no Secure Enclave") }
let key = try SecureEnclave.P256.Signing.PrivateKey()
setlinebuf(stdout)
print(hex(key.publicKey.x963Representation))
while let line = readLine() {
  let digits = Array(line)
  let bytes = stride(from: 0, to: digits.count, by: 2).map { UInt8(String(digits[$0...$0 + 1]), radix: 16)! }
  print(hex(try key.signature(for: Data(bytes)).derRepresentation))
}
