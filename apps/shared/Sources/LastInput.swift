// What an agent last sent the model (`last_input_v1`).
// Shared by Tend for Mac and the iOS app.
import Foundation

/// The last model request of an agent's main conversation: about the context
/// a resumed conversation sends again once the provider's cache has expired.
struct TendLastInput: Decodable, Hashable, Sendable {
    let tokens: Int
    let at: String
    let cacheTTLSeconds: Int?

    enum CodingKeys: String, CodingKey {
        case tokens, at
        case cacheTTLSeconds = "cache_ttl_secs"
    }

    /// Whole seconds are enough here, and tendd's nanoseconds are more than
    /// the formatter reads.
    var date: Date? {
        try? Date(at.replacing(/\.[0-9]+/, with: ""), strategy: .iso8601)
    }

    /// `950`, `150k` or `1.2M`, as tendd's `LastInput::tokens_label`.
    var size: String {
        switch tokens {
        case ..<1_000: "\(tokens)"
        case ..<999_500: "\((tokens + 500) / 1_000)k"
        default: String(format: "%.1fM", locale: Locale(identifier: "en_US_POSIX"), Double(tokens) / 1_000_000)
        }
    }

    /// The provider's cache time has passed. False when it is unknown.
    func cacheMayHaveExpired(now: Date = .now) -> Bool {
        guard let date, let cacheTTLSeconds else { return false }
        return now.timeIntervalSince(date) >= Double(cacheTTLSeconds)
    }

    /// `~150k tokens · 1 hr. ago · cache may have expired`, or nil while the
    /// agent runs, when its cache is in use.
    func text(state: String, now: Date = .now) -> String? {
        guard let date, state != "working", state != "starting" else { return nil }
        let age = date.formatted(.relative(presentation: .numeric, unitsStyle: .abbreviated))
        return cacheMayHaveExpired(now: now)
            ? String(localized: "~\(size) tokens · \(age) · cache may have expired")
            : String(localized: "~\(size) tokens · \(age)")
    }
}

extension KeyedDecodingContainer {
    /// A synthesized `init(from:)` picks this over the standard one: a
    /// malformed `last_input` leaves that agent without it, and never costs
    /// the agent or the list it is in.
    func decodeIfPresent(_: TendLastInput.Type, forKey key: Key) throws -> TendLastInput? {
        try? decode(TendLastInput.self, forKey: key)
    }
}
