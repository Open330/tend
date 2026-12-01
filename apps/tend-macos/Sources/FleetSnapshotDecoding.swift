import Foundation

/// A Fleet snapshot is about half a megabyte, and each Fleet event (several
/// a minute) fetches all of it, although an event usually changes one host.
/// Each host's JSON is decoded only when its bytes differ from the last
/// snapshot's; an unchanged host reuses the value decoded then. Anything the
/// scan does not recognise returns nil, and the caller decodes the whole
/// response as before.
struct TendFleetHostDecodeCache {
    private var previous: [(bytes: Data, host: TendFleetHost)] = []
    /// Hosts decoded by the last call (the rest were reused); for tests.
    private(set) var lastDecodedCount = 0

    /// The hosts of a `fleet_snapshot` response, or nil when `response` is
    /// not a successful one in the expected shape.
    mutating func hosts(fromResponse response: Data) throws -> [TendFleetHost]? {
        try decode(response, partial: false)?.hosts
    }

    /// The hosts of a `fleet_snapshot` response and their content stamps
    /// (empty from a daemon without `fleet_host_revisions_v1`). `partial`: the
    /// response carries only some hosts, so the cached bytes of the others
    /// are kept for the next full read.
    mutating func decode(
        _ response: Data,
        partial: Bool
    ) throws -> (hosts: [TendFleetHost], revisions: [String: UInt64])? {
        guard let scan = TendFleetSnapshotScanner.scan(response) else { return nil }
        let decoder = JSONDecoder()
        // Everything but the hosts' contents is checked by the decoder the
        // full path uses: the response with an empty host list must decode
        // and say ok, or the full decode runs and reports what it reports.
        var envelope = Data(response[response.startIndex..<scan.array.lowerBound])
        envelope.append(contentsOf: "[]".utf8)
        envelope.append(response[scan.array.upperBound...])
        guard let checked = try? decoder.decode(TendIPCResponse.self, from: envelope),
              checked.ok, checked.fleet != nil else { return nil }
        let revisions = checked.fleetRevisions ?? [:]
        let slices = scan.hosts
        var hosts: [TendFleetHost] = []
        var cached: [(bytes: Data, host: TendFleetHost)] = []
        hosts.reserveCapacity(slices.count)
        cached.reserveCapacity(slices.count)
        var decoded = 0
        for (index, range) in slices.enumerated() {
            let bytes = response.subdata(in: range)
            let host: TendFleetHost
            // Hosts keep their order, so the same position is checked
            // first; a host added or removed falls back to a search.
            if previous.indices.contains(index), previous[index].bytes == bytes {
                host = previous[index].host
                TendPerf.count("fleet.host.reused")
            } else if let match = previous.first(where: { $0.bytes == bytes }) {
                host = match.host
                TendPerf.count("fleet.host.reused")
            } else {
                host = try decoder.decode(TendFleetHost.self, from: bytes)
                decoded += 1
                TendPerf.count("fleet.host.decoded")
            }
            hosts.append(host)
            cached.append((bytes, host))
        }
        if partial {
            let replaced = Set(hosts.map(\.alias))
            previous = previous.filter { !replaced.contains($0.host.alias) } + cached
        } else {
            previous = cached
        }
        lastDecodedCount = decoded
        return (hosts, revisions)
    }

    mutating func reset() {
        previous = []
    }
}

/// Finds the byte range of each element of `fleet.hosts` in a response
/// line without decoding it: strings are skipped with their escapes, and
/// nesting is tracked by brackets. Only `{"ok":true, …, "fleet":{…,
/// "hosts":[…]}}` is accepted; anything else returns nil.
enum TendFleetSnapshotScanner {
    struct Scan {
        /// The `hosts` array, brackets included.
        let array: Range<Data.Index>
        /// Each element of it.
        let hosts: [Range<Data.Index>]
    }

    static func scan(_ data: Data) -> Scan? {
        let found = data.withUnsafeBytes { raw -> (array: Range<Int>, hosts: [Range<Int>])? in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return nil }
            return Scanner(bytes: UnsafeBufferPointer(start: base, count: raw.count)).response()
        }
        guard let found else { return nil }
        let shift = { (range: Range<Int>) in (data.startIndex + range.lowerBound)..<(data.startIndex + range.upperBound) }
        return Scan(array: shift(found.array), hosts: found.hosts.map(shift))
    }

    static func hostSlices(in data: Data) -> [Range<Data.Index>]? {
        scan(data)?.hosts
    }

    private final class Scanner {
        let bytes: UnsafeBufferPointer<UInt8>
        private(set) var at = 0
        /// Deeper values are left to the full decoder: a host decoded on its
        /// own must not get past a nesting limit the whole response hits.
        /// Real hosts nest a few levels; this is far below Foundation's.
        static let maximumDepth = 64

        init(bytes: UnsafeBufferPointer<UInt8>) {
            self.bytes = bytes
        }

        func response() -> (array: Range<Int>, hosts: [Range<Int>])? {
            var ok = false
            var hosts: (array: Range<Int>, hosts: [Range<Int>])?
            let parsed = object { key in
                switch key {
                case "ok":
                    ok = literal("true")
                    return ok || skipValue()
                case "fleet":
                    var found: (array: Range<Int>, hosts: [Range<Int>])?
                    let parsed = object { key in
                        guard key == "hosts" else { return skipValue() }
                        let start = at
                        guard let elements = array() else { return false }
                        found = (start..<at, elements)
                        return true
                    }
                    hosts = found
                    return parsed
                default:
                    return skipValue()
                }
            }
            skipWhitespace()
            guard parsed, ok, at == bytes.count else { return nil }
            return hosts
        }

        /// Calls `member` with each key, positioned at its value; `member`
        /// consumes the value and returns false to fail.
        func object(_ member: (String) -> Bool) -> Bool {
            skipWhitespace()
            guard consume(UInt8(ascii: "{")) else { return false }
            skipWhitespace()
            if consume(UInt8(ascii: "}")) { return true }
            // A repeated key is left to the full decoder, whose choice of
            // which one counts is the one that matters.
            var seen = Set<String>()
            while true {
                skipWhitespace()
                // An escaped key could spell a name the decoder would match;
                // leave such a response to it.
                guard let key = string(), !key.contains("\\"), seen.insert(key).inserted else { return false }
                skipWhitespace()
                guard consume(UInt8(ascii: ":")) else { return false }
                skipWhitespace()
                guard member(key) else { return false }
                skipWhitespace()
                if consume(UInt8(ascii: ",")) { continue }
                return consume(UInt8(ascii: "}"))
            }
        }

        /// The ranges of each element of an array.
        func array() -> [Range<Int>]? {
            skipWhitespace()
            guard consume(UInt8(ascii: "[")) else { return nil }
            var elements: [Range<Int>] = []
            skipWhitespace()
            if consume(UInt8(ascii: "]")) { return elements }
            while true {
                skipWhitespace()
                let start = at
                guard skipValue() else { return nil }
                elements.append(start..<at)
                skipWhitespace()
                if consume(UInt8(ascii: ",")) { continue }
                return consume(UInt8(ascii: "]")) ? elements : nil
            }
        }

        /// Skips one value of any kind.
        func skipValue() -> Bool {
            skipWhitespace()
            guard at < bytes.count else { return false }
            switch bytes[at] {
            case UInt8(ascii: "\""):
                return skipString()
            case UInt8(ascii: "{"), UInt8(ascii: "["):
                // Strings are skipped whole, so brackets inside them never
                // count; the closing bracket must match the opening one.
                var stack: [UInt8] = []
                while at < bytes.count {
                    let byte = bytes[at]
                    switch byte {
                    case UInt8(ascii: "\""):
                        guard skipString() else { return false }
                        continue
                    case UInt8(ascii: "{"):
                        stack.append(UInt8(ascii: "}"))
                        guard stack.count <= Self.maximumDepth else { return false }
                    case UInt8(ascii: "["):
                        stack.append(UInt8(ascii: "]"))
                        guard stack.count <= Self.maximumDepth else { return false }
                    case UInt8(ascii: "}"), UInt8(ascii: "]"):
                        guard stack.popLast() == byte else { return false }
                        if stack.isEmpty {
                            at += 1
                            return true
                        }
                    default:
                        break
                    }
                    at += 1
                }
                return false
            default:
                // A number or a literal: up to the next delimiter.
                let start = at
                while at < bytes.count {
                    switch bytes[at] {
                    case UInt8(ascii: ","), UInt8(ascii: "}"), UInt8(ascii: "]"),
                         UInt8(ascii: " "), UInt8(ascii: "\n"), UInt8(ascii: "\r"), UInt8(ascii: "\t"):
                        return at > start
                    default:
                        at += 1
                    }
                }
                return at > start
            }
        }

        func literal(_ word: StaticString) -> Bool {
            let count = word.utf8CodeUnitCount
            guard at + count <= bytes.count else { return false }
            let matches = word.withUTF8Buffer { expected in
                (0..<count).allSatisfy { bytes[at + $0] == expected[$0] }
            }
            guard matches else { return false }
            // The literal must end here, not merely start the next token.
            let end = at + count
            if end < bytes.count {
                switch bytes[end] {
                case UInt8(ascii: ","), UInt8(ascii: "}"), UInt8(ascii: "]"),
                     UInt8(ascii: " "), UInt8(ascii: "\n"), UInt8(ascii: "\r"), UInt8(ascii: "\t"):
                    break
                default:
                    return false
                }
            }
            at = end
            return true
        }

        /// A key: its raw bytes between the quotes. Keys with escapes never
        /// match the plain names looked for, which is the safe outcome.
        func string() -> String? {
            let start = at
            guard skipString() else { return nil }
            return String(decoding: UnsafeBufferPointer(rebasing: bytes[(start + 1)..<(at - 1)]), as: UTF8.self)
        }

        func skipString() -> Bool {
            guard consume(UInt8(ascii: "\"")) else { return false }
            while at < bytes.count {
                switch bytes[at] {
                case UInt8(ascii: "\\"):
                    at += 2
                case UInt8(ascii: "\""):
                    at += 1
                    return true
                default:
                    at += 1
                }
            }
            return false
        }

        func skipWhitespace() {
            while at < bytes.count {
                switch bytes[at] {
                case UInt8(ascii: " "), UInt8(ascii: "\n"), UInt8(ascii: "\r"), UInt8(ascii: "\t"):
                    at += 1
                default:
                    return
                }
            }
        }

        func consume(_ byte: UInt8) -> Bool {
            guard at < bytes.count, bytes[at] == byte else { return false }
            at += 1
            return true
        }
    }
}

/// Folds a `fleet_snapshot` narrowed to some hosts into the Fleet on screen.
enum TendFleetDelta {
    enum Result: Equatable {
        case merged([TendFleetHost])
        /// A requested host is missing from the answer, or new to the
        /// Fleet: only a whole read keeps membership and order right.
        case needsFullRead
    }

    static func merge(_ read: [TendFleetHost], requested: [String], into current: [TendFleetHost]) -> Result {
        let byAlias = Dictionary(read.map { ($0.alias, $0) }, uniquingKeysWith: { _, last in last })
        guard requested.allSatisfy({ byAlias[$0] != nil }),
              byAlias.keys.allSatisfy({ alias in current.contains { $0.alias == alias } }) else {
            return .needsFullRead
        }
        return .merged(current.map { byAlias[$0.alias] ?? $0 })
    }
}

/// Which Fleet hosts are on screen at which content stamp, and what the next
/// read must cover. A stamp counts as held only once every read of its
/// refresh succeeded and the result was applied (`committed`); a failed read
/// puts what it covered back (`failed`).
struct TendFleetStamps {
    struct Read: Equatable {
        /// The whole Fleet, in order.
        let full: Bool
        let hosts: [String]
        /// The newest stamp each host's updates named, to restore on failure.
        fileprivate let stamps: [String: UInt64]
    }

    /// The live stream stamps its updates, so single hosts can be read.
    private(set) var deltas = false
    private(set) var held: [String: UInt64] = [:]
    private var pending: [String: UInt64] = [:]
    private var fullPending = false

    mutating func reset() {
        deltas = false
        held.removeAll()
        pending.removeAll()
    }

    /// A stream was acknowledged: one whole read, then single hosts when
    /// the daemon stamps them.
    mutating func connected(deltas: Bool) {
        reset()
        self.deltas = deltas
        fullPending = true
    }

    mutating func needFullRead() {
        fullPending = true
    }

    /// Whether a (non-mailbox) update needs a read; notes what to read.
    mutating func needsRead(_ update: TendFleetUpdate) -> Bool {
        guard deltas, update.resync != true, let stamp = update.contentRevision else {
            fullPending = true
            return true
        }
        if let known = held[update.host], known >= stamp { return false }
        pending[update.host] = max(pending[update.host] ?? 0, stamp)
        return true
    }

    /// What the next read covers, or nil when everything asked for is held.
    mutating func take() -> Read? {
        defer { pending.removeAll() }
        if fullPending || !deltas {
            fullPending = false
            return Read(full: true, hosts: [], stamps: [:])
        }
        let ahead = pending.filter { alias, stamp in (held[alias] ?? 0) < stamp }
        guard !ahead.isEmpty else { return nil }
        return Read(full: false, hosts: ahead.keys.sorted(), stamps: ahead)
    }

    /// Every read of a refresh succeeded and its result is applied.
    mutating func committed(full: Bool, revisions: [String: UInt64]) {
        if full {
            held = revisions
        } else {
            for (alias, stamp) in revisions { held[alias] = max(held[alias] ?? 0, stamp) }
        }
    }

    /// A read failed or was dropped: what it covered is read again.
    mutating func failed(_ read: Read) {
        if read.full {
            fullPending = true
        } else {
            for (alias, stamp) in read.stamps { pending[alias] = max(pending[alias] ?? 0, stamp) }
        }
    }
}
