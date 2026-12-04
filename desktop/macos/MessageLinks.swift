import Foundation

// Match the engine's strict message address; Foundation URL normalization must not hide extra path components.
func peerlyMessageID(_ raw: String) -> String? {
    let prefix = "starling://messages/"
    guard raw.hasPrefix(prefix) else { return nil }
    let id = String(raw.dropFirst(prefix.count))
    let bytes = Array(id.utf8)
    let alphabet = Array("0123456789ABCDEFGHJKMNPQRSTVWXYZ".utf8)
    guard bytes.count == 26, (48...55).contains(bytes[0]), bytes.allSatisfy({ alphabet.contains($0) }) else { return nil }
    return id
}

// Cold-start clicks wait for the tray's explicit readiness, and leave the queue only after a successful pipe write.
// Nothing is persisted or replayed on a later launch.
struct MessageLinks {
    private(set) var pending: [String] = []
    mutating func accept(_ raw: String) -> Bool {
        guard let id = peerlyMessageID(raw) else { return false }
        if !pending.contains(id) { pending.append(id) }
        return true
    }
    mutating func flush(_ send: (String) -> Bool) {
        while let id = pending.first {
            guard send(id) else { return }
            pending.removeFirst()
        }
    }
}
