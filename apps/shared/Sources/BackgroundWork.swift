// What an idle agent left running when its turn ended (`background_work_v1`).
// Shared by Tend for Mac and the iOS app.
import Foundation

/// Counts of the shells, agents and tasks an agent waits on by itself, and
/// of its own scheduled prompts. All zero: the agent said nothing was left.
struct TendBackgroundWork: Decodable, Hashable, Sendable {
    var shells = 0
    var agents = 0
    var others = 0
    var scheduled = 0

    enum CodingKeys: String, CodingKey { case shells, agents, others, scheduled }

    init(shells: Int = 0, agents: Int = 0, others: Int = 0, scheduled: Int = 0) {
        self.shells = shells
        self.agents = agents
        self.others = others
        self.scheduled = scheduled
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        shells = try values.decodeIfPresent(Int.self, forKey: .shells) ?? 0
        agents = try values.decodeIfPresent(Int.self, forKey: .agents) ?? 0
        others = try values.decodeIfPresent(Int.self, forKey: .others) ?? 0
        scheduled = try values.decodeIfPresent(Int.self, forKey: .scheduled) ?? 0
    }

    var isEmpty: Bool { shells <= 0 && agents <= 0 && others <= 0 && scheduled <= 0 }

    /// `Shells 1 · Scheduled 2`, or `None left` when all zero.
    var text: String {
        if isEmpty { return String(localized: "None left") }
        return [
            shells > 0 ? String(localized: "Shells \(shells)") : nil,
            agents > 0 ? String(localized: "Agents \(agents)") : nil,
            others > 0 ? String(localized: "Tasks \(others)") : nil,
            scheduled > 0 ? String(localized: "Scheduled \(scheduled)") : nil,
        ].compactMap { $0 }.joined(separator: " · ")
    }
}

extension KeyedDecodingContainer {
    /// As for `TendLastInput`: a malformed `background` reads as unknown and
    /// never costs the agent or the list it is in.
    func decodeIfPresent(_: TendBackgroundWork.Type, forKey key: Key) throws -> TendBackgroundWork? {
        try? decode(TendBackgroundWork.self, forKey: key)
    }
}
