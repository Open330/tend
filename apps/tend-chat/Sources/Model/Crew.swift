// A room in the chat: one tmux session on one computer, with every helper
// (agent window) running in it. A session with one helper is that helper's
// room; with several, the room's character is made of their pieces.
import Foundation

struct Crew: Identifiable, Hashable, Sendable {
    let id: String
    let host: String
    /// The tmux session's name, or the helper's handle when it has none.
    let name: String
    /// In pane order: the oldest window first.
    let members: [Helper]
    let look: BlobLook

    var single: Helper? { members.count == 1 ? members[0] : nil }
    var memberIDs: Set<String> { Set(members.map(\.id)) }

    /// The most pressing state among its helpers.
    var state: HelperState { HelperOrder.sorted(members).first?.state ?? .offline }
    var waiting: Int { members.filter { $0.state == .needsYou }.count }

    /// Who a message typed in this room goes to when none was picked: one
    /// that needs you, else the one active most recently.
    var lead: Helper? {
        members.first { $0.state == .needsYou }
            ?? members.filter { $0.state == .working }.max { ($0.since ?? .distantPast) < ($1.since ?? .distantPast) }
            ?? members.max { ($0.since ?? .distantPast) < ($1.since ?? .distantPast) }
    }

    /// Rooms from helpers: one per tmux session per computer.
    static func group(_ helpers: [Helper], letters: Bool) -> [String: Crew] {
        var byRoom: [String: [Helper]] = [:]
        for helper in helpers { byRoom[helper.roomID, default: []].append(helper) }
        var crews: [String: Crew] = [:]
        for (id, members) in byRoom {
            let ordered = members.sorted { $0.paneNumber != $1.paneNumber ? $0.paneNumber < $1.paneNumber : $0.id < $1.id }
            let first = ordered[0]
            let name = first.session ?? first.handle
            var look: BlobLook
            if ordered.count == 1 {
                look = first.look
            } else {
                look = .seeded(id, letter: BlobLook.initial(of: name))
                if letters { look.shape = .letter }
            }
            crews[id] = Crew(id: id, host: first.host, name: name, members: ordered, look: look)
        }
        return crews
    }
}
