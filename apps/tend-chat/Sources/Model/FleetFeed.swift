// Turns fleet snapshots into the chat: helpers with handles, and the
// messages a change between two snapshots is worth (a helper finished,
// asks something, started, went away). Pure, so the demo fleet and the
// tests use the same rules as a paired dashboard.
import Foundation

enum FleetFeed {
    /// How long an idle helper still reads as "finished" rather than resting.
    static let finishedWindow: TimeInterval = 6 * 3600

    static func computers(_ fleet: WireFleet) -> [Computer] {
        fleet.hosts
            .map { Computer(alias: $0.alias, online: $0.online, local: $0.local) }
            .sorted { $0.local != $1.local ? $0.local : $0.alias.localizedStandardCompare($1.alias) == .orderedAscending }
    }

    /// Live helpers (agents with a pane that have not stopped), with
    /// handles unique across the fleet. `previous` keeps handles stable.
    static func helpers(_ fleet: WireFleet, previous: [String: Helper] = [:], now: Date = Date()) -> [Helper] {
        var taken = Set(previous.values.map(\.handle))
        var result: [Helper] = []
        for host in fleet.hosts {
            for agent in host.agents where agent.pane != nil && agent.state != "stopped" && !agent.sessionID.isEmpty {
                let id = "\(host.alias)/\(agent.sessionID)"
                let title = Self.title(agent)
                let handle: String
                if let kept = previous[id]?.handle {
                    handle = kept
                } else {
                    handle = Self.uniqueHandle(Self.handle(from: title, fallback: agent.kind), taken: &taken)
                }
                result.append(Helper(
                    host: host.alias,
                    sessionID: agent.sessionID,
                    kind: agent.kind,
                    title: title,
                    project: agent.cwd?.split(separator: "/").last.map(String.init),
                    state: state(agent, hostOnline: host.online, now: now),
                    question: (agent.awaitingReply || agent.state == "waiting") ? (agent.lastNotification ?? agent.lastResponse?.lastParagraph) : nil,
                    lastPrompt: agent.lastPrompt,
                    lastResponse: agent.lastResponse,
                    lastResponseAt: agent.lastResponseAt ?? (agent.state == "idle" ? agent.stateEnteredAt : nil),
                    since: agent.stateEnteredAt ?? agent.lastActivityAt,
                    recap: agent.recap,
                    handle: handle,
                    session: agent.tmuxSession,
                    server: agent.tmuxServer,
                    pane: agent.pane
                ))
            }
        }
        // Same-named sessions on two tmux servers of one computer: only
        // then does the server go into the room's key.
        var servers: [String: Set<String>] = [:]
        for helper in result {
            if let session = helper.session { servers["\(helper.host)#\(session)", default: []].insert(helper.server ?? "") }
        }
        for index in result.indices {
            if let session = result[index].session, (servers["\(result[index].host)#\(session)"]?.count ?? 0) > 1 {
                result[index].serverInRoom = result[index].server ?? "-"
            }
        }
        return result.sorted { ($0.since ?? .distantPast) > ($1.since ?? .distantPast) }
    }

    static func state(_ agent: WireAgent, hostOnline: Bool, now: Date) -> HelperState {
        if !hostOnline { return .offline }
        if agent.awaitingReply || agent.state == "waiting" || agent.state == "needs_attention" { return .needsYou }
        if agent.state == "working" || agent.state == "starting" { return .working }
        if let at = agent.lastResponseAt ?? agent.stateEnteredAt, now.timeIntervalSince(at) < finishedWindow, agent.lastResponse != nil {
            return .finished
        }
        return .idle
    }

    static func title(_ agent: WireAgent) -> String {
        for candidate in [agent.aiTitle, agent.recap, agent.lastPrompt, agent.lastNotification] {
            if let line = candidate?.firstLine { return String(line.prefix(80)) }
        }
        return agent.kind == "codex" ? "Codex" : "Claude"
    }

    /// "Cut the cache warm-up time in half" → "cache-warm": the first two
    /// words that carry meaning, lowercased; letters of any script, so
    /// "스토리지 이전 준비" → "스토리지-이전".
    static func handle(from title: String, fallback: String) -> String {
        let skip: Set<String> = ["the", "a", "an", "to", "of", "in", "on", "for", "and", "add", "fix", "make", "cut", "write", "into", "with", "time", "half", "now", "please"]
        let words = title.lowercased()
            .split(whereSeparator: { !($0.isLetter || $0.isNumber) })
            .map(String.init)
            .filter { ($0.count > 1 || !$0.allSatisfy(\.isASCII)) && !skip.contains($0) }
        let picked = words.prefix(2).joined(separator: "-")
        if !picked.isEmpty { return String(picked.prefix(24)) }
        return fallback == "codex" ? "codex" : "claude"
    }

    static func uniqueHandle(_ base: String, taken: inout Set<String>) -> String {
        var candidate = base
        var number = 2
        while taken.contains(candidate) {
            candidate = "\(base)-\(number)"
            number += 1
        }
        taken.insert(candidate)
        return candidate
    }

    /// What changed between two looks at the fleet, as messages. The first
    /// look (`old` empty) gives Tend's greeting plus what is open now.
    static func messages(old: [String: Helper], new: [Helper], computers: [Computer], first: Bool, now: Date = Date()) -> [ChatMessage] {
        var out: [ChatMessage] = []
        if first {
            out.append(ChatMessage(id: "hello-\(now.timeIntervalSince1970)", line: greeting(new, computers: computers), at: now))
            // Each helper's last exchange goes into its thread; what is open
            // (asking, just finished) into the main chat as well.
            for helper in new.reversed() {
                out += history(helper, now: now)
            }
            // Results so far stay in their threads; Tend lists who finished
            // in one card instead of a screenful of reports.
            let finished = new.filter { $0.state == .finished && $0.lastResponse != nil }.map(\.id)
            if !finished.isEmpty {
                out.append(ChatMessage(id: "recent-\(finished.joined().stableHash)", line: .recentFinished, at: now, kind: .roster(helperIDs: finished)))
            }
            return out
        }
        for helper in new {
            guard let before = old[helper.id] else {
                out.append(ChatMessage(id: "start-\(helper.id)-\(now.timeIntervalSince1970)", author: .helper(helper.id), line: .startingOn(title: helper.title), at: now, thread: helper.id))
                continue
            }
            if helper.state == .needsYou, before.state != .needsYou {
                out.append(ask(helper, now: now))
            } else if let response = helper.lastResponse, response != before.lastResponse, helper.state != .working {
                out.append(answer(helper, response: response, at: helper.lastResponseAt ?? now))
            } else if helper.state == .working, before.state != .working, let prompt = helper.lastPrompt, prompt != before.lastPrompt {
                out.append(ChatMessage(id: "prompt-\(helper.id)-\(prompt.stableHash)", line: .newInstruction(handle: helper.handle, prompt: prompt.firstLine ?? prompt), at: now, thread: helper.id, inMain: false))
            }
            if helper.state == .offline, before.state != .offline {
                out.append(ChatMessage(id: "off-\(helper.id)-\(now.timeIntervalSince1970)", line: .lostTouch(host: helper.host, handle: helper.handle), at: now, thread: helper.id))
            }
        }
        let live = Set(new.map(\.id))
        for gone in old.values where !live.contains(gone.id) {
            out.append(ChatMessage(id: "gone-\(gone.id)", line: .wrappedUp(handle: gone.handle), at: now, thread: gone.id, inMain: false))
        }
        return out
    }

    static func greeting(_ helpers: [Helper], computers: [Computer]) -> TendLine {
        .greeting(
            helpers: helpers.count,
            online: computers.filter(\.online).count,
            computers: computers.count,
            working: helpers.filter { $0.state == .working }.count,
            waiting: helpers.filter { $0.state == .needsYou }.count
        )
    }

    private static func history(_ helper: Helper, now: Date) -> [ChatMessage] {
        var out: [ChatMessage] = []
        if let prompt = helper.lastPrompt {
            out.append(ChatMessage(id: "p0-\(helper.id)", author: .me, text: prompt, at: helper.since ?? now, thread: helper.id, recipients: [helper.id], inMain: false))
        }
        switch helper.state {
        case .needsYou:
            out.append(ask(helper, now: helper.since ?? now))
        case .finished, .working, .idle, .offline:
            if let response = helper.lastResponse {
                var message = answer(helper, response: response, at: helper.lastResponseAt ?? now)
                message.inMain = false
                out.append(message)
            }
        }
        return out
    }

    private static func ask(_ helper: Helper, now: Date) -> ChatMessage {
        let question = helper.question ?? TendLine.needYou.text
        var message = ChatMessage(id: "ask-\(helper.id)-\(question.stableHash)", author: .helper(helper.id), text: question, at: now, kind: .question(options: options(in: question)), attachments: Attachment.found(in: question), thread: helper.id)
        if helper.question == nil { message.line = .needYou }
        return message
    }

    private static func answer(_ helper: Helper, response: String, at: Date) -> ChatMessage {
        ChatMessage(id: "re-\(helper.id)-\(response.stableHash)", author: .helper(helper.id), text: response, at: at, attachments: Attachment.found(in: response), thread: helper.id)
    }

    /// Options a question spells out as a list ("1. merge now", "- wait").
    static func options(in question: String) -> [String] {
        let lines = question.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }
        var found: [String] = []
        for line in lines {
            if let range = line.range(of: #"^(\d+[.)]|[-*•])\s+"#, options: .regularExpression) {
                let option = String(line[range.upperBound...]).trimmingCharacters(in: .whitespaces)
                if !option.isEmpty, option.count <= 60 { found.append(option) }
            }
        }
        return found.count >= 2 && found.count <= 5 ? found : []
    }
}

extension String {
    /// FNV-1a of the text: the same in every run, unlike `hashValue`, so a
    /// message keeps its id across launches.
    var stableHash: String {
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        for byte in utf8 {
            hash ^= UInt64(byte)
            hash = hash &* 0x0000_0100_0000_01b3
        }
        return String(hash, radix: 36)
    }

    /// The last paragraph: where an agent usually asks its question.
    var lastParagraph: String? {
        components(separatedBy: "\n\n").last { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }?
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }
}
