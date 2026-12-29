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
            for agent in host.agents where isLive(agent) {
                result.append(helper(agent, host: host.alias, online: host.online, previous: previous, taken: &taken, now: now))
            }
        }
        return result.sorted { ($0.since ?? .distantPast) > ($1.since ?? .distantPast) }
    }

    /// States in which a helper waits on you with a question
    /// (`last_notification`), with or without `awaiting_reply`.
    static let waitingStates: Set<String> = ["waiting", "waiting_input", "waiting_choice"]

    static func isLive(_ agent: WireAgent) -> Bool {
        agent.pane != nil && agent.state != "stopped" && !agent.sessionID.isEmpty
    }

    static func helper(_ agent: WireAgent, host: String, online: Bool, previous: [String: Helper], taken: inout Set<String>, now: Date) -> Helper {
        let title = Self.title(agent)
        let handle = previous["\(host)/\(agent.sessionID)"]?.handle
            ?? Self.uniqueHandle(Self.handle(from: title, fallback: agent.kind), taken: &taken)
        let asking = agent.awaitingReply || waitingStates.contains(agent.state)
        // Waiting for input or a choice without `awaiting_reply`: asked when
        // it entered that state (the dashboard records the question so too).
        let choosing = agent.state == "waiting_input" || agent.state == "waiting_choice"
        return Helper(
            host: host,
            sessionID: agent.sessionID,
            kind: agent.kind,
            title: title,
            project: agent.cwd?.split(separator: "/").last.map(String.init),
            state: state(agent, hostOnline: online, now: now),
            question: asking ? (agent.awaitingQuestion ?? agent.lastNotification ?? agent.lastResponse?.lastParagraph) : nil,
            questionSince: asking ? agent.awaitingSince ?? (choosing ? agent.stateEnteredAt : nil) : nil,
            lastPrompt: agent.lastPrompt,
            lastResponse: agent.lastResponse,
            lastResponseAt: agent.lastResponseAt ?? (agent.state == "idle" ? agent.stateEnteredAt : nil),
            responseStamp: agent.lastResponseAt,
            since: agent.stateEnteredAt ?? agent.lastActivityAt,
            recap: agent.recap,
            handle: handle,
            session: agent.tmuxSession,
            pane: agent.pane
        )
    }

    /// The chat history the dashboard kept since the last look
    /// (`chat_events`), in order: each event is one helper's snapshot at a
    /// new answer or question, so answers a later snapshot overwrote, a new
    /// helper's first answer and questions asked one after another still
    /// show. Returns `previous` with every event applied, the baseline the
    /// next snapshot is compared with, so nothing shows twice.
    static func replay(_ events: [WireChatEvent], previous: [String: Helper], now: Date) -> (messages: [ChatMessage], helpers: [String: Helper]) {
        var baseline = previous
        var taken = Set(previous.values.map(\.handle))
        var out: [ChatMessage] = []
        for event in events.sorted(by: { $0.seq < $1.seq }) where !event.agent.sessionID.isEmpty {
            let helper = Self.helper(event.agent, host: event.host, online: true, previous: baseline, taken: &taken, now: now)
            let before = baseline[helper.id]
            var lines: [ChatMessage] = []
            if before == nil {
                lines.append(ChatMessage(id: "start-\(helper.id)-s\(event.seq)", author: .helper(helper.id), line: .startingOn(title: helper.title), at: helper.since ?? now, thread: helper.id))
            }
            let (answer, ask) = turn(helper, before: before, now: now, seq: event.seq)
            lines += [answer, ask].compactMap { $0 }
            // Its room as the event saw it: one that has stopped since has
            // no other to take its lines.
            for index in lines.indices { lines[index].room = helper.roomID }
            out += lines
            // A helper that has already stopped stays out of the baseline
            // (or as it was), so the next snapshot says it left only once.
            if isLive(event.agent) { baseline[helper.id] = helper }
        }
        return (out, baseline)
    }

    static func state(_ agent: WireAgent, hostOnline: Bool, now: Date) -> HelperState {
        if !hostOnline { return .offline }
        if agent.awaitingReply || waitingStates.contains(agent.state) || agent.state == "needs_attention" { return .needsYou }
        if agent.state == "working" || agent.state == "starting" { return .working }
        if let at = agent.lastResponseAt ?? agent.stateEnteredAt, now.timeIntervalSince(at) < finishedWindow, agent.lastResponse != nil {
            return .finished
        }
        return .idle
    }

    static func title(_ agent: WireAgent) -> String {
        for candidate in [agent.aiTitle, agent.recap, agent.lastPrompt, ["working", "idle", "stopped"].contains(agent.state) ? nil : agent.lastNotification] {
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
            let before = old[helper.id]
            if before == nil {
                out.append(ChatMessage(id: "start-\(helper.id)-\(now.timeIntervalSince1970)", author: .helper(helper.id), line: .startingOn(title: helper.title), at: now, thread: helper.id))
            }
            let (answer, ask) = turn(helper, before: before, now: now)
            if let answer { out.append(answer) }
            if let before, helper.state == .working, before.state != .working, let prompt = helper.lastPrompt, prompt != before.lastPrompt {
                out.append(ChatMessage(id: "prompt-\(helper.id)-\(prompt.stableHash)", line: .newInstruction(handle: helper.handle, prompt: prompt.firstLine ?? prompt), at: now, thread: helper.id, inMain: false))
            }
            if let ask { out.append(ask) }
            guard let before else { continue }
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
        // The answer goes in the thread in every state: one that is asking
        // keeps it too (later looks see the same text and add nothing).
        if let response = helper.lastResponse, !(helper.state == .needsYou && isOnlyTheQuestion(helper, response: response)) {
            var message = answer(helper, response: response, at: helper.lastResponseAt ?? now)
            message.inMain = false
            out.append(message)
        }
        if helper.state == .needsYou {
            out.append(ask(helper, now: helper.since ?? now))
        }
        return out
    }

    /// One helper's new answer and new question between `before` and now.
    /// Each on its own: one look can catch a turn's answer together with a
    /// question, and a turn that ended between two looks still leaves its
    /// answer (it is final once it is `last_response`, whatever state the
    /// helper is in now). A helper seen for the first time shows the answer
    /// it already has. `seq`: from a replayed event, which the dashboard
    /// records only at a new answer or question.
    static func turn(_ helper: Helper, before: Helper?, now: Date, seq: UInt64? = nil) -> (answer: ChatMessage?, ask: ChatMessage?) {
        var asks = isNewQuestion(helper, before: before)
        var answered = true
        // A snapshot without stamps whose answer is other words: a turn of
        // its own, even in words shown before (A, B, then A again).
        var change: String?
        if let before {
            answered = isNewAnswer(helper, before: before)
            if seq != nil, !asks, !answered {
                // The dashboard records an event only at a new answer or
                // question. Asking: the same question again (with a since,
                // that says; equal, the event was seen already), and the
                // answer before it is not shown again. Otherwise the same
                // words answered again, unless both stamps say they are not.
                if helper.state == .needsYou {
                    asks = helper.questionSince == nil
                } else {
                    answered = helper.responseStamp == nil || before.responseStamp == nil
                }
            }
            if seq == nil, answered, helper.responseStamp == nil, helper.lastResponse != before.lastResponse {
                // When it was seen and what it replaced: shown once, as the
                // next look compares with this one.
                change = "c\(Int64((now.timeIntervalSince1970 * 1000).rounded()))-\((before.lastResponse ?? "").stableHash)"
            }
        }
        var answer: ChatMessage?
        if answered, let response = helper.lastResponse, !(asks && isOnlyTheQuestion(helper, response: response)) {
            var message = self.answer(helper, response: response, at: helper.lastResponseAt ?? now, seq: seq, change: change)
            // The question it ends with goes to the main chat as the ask;
            // the whole answer stays in the thread.
            if asks { message.inMain = false }
            answer = message
        }
        return (answer, asks ? ask(helper, now: seq == nil ? now : helper.questionSince ?? now, seq: seq) : nil)
    }

    /// It asks something the last look did not: it just started asking, or
    /// asks another question (other words, or the same asked again).
    static func isNewQuestion(_ helper: Helper, before: Helper?) -> Bool {
        guard helper.state == .needsYou else { return false }
        guard let before, before.state == .needsYou else { return true }
        if helper.question != before.question { return true }
        if let since = helper.questionSince, let was = before.questionSince { return since != was }
        return false
    }

    private static func ask(_ helper: Helper, now: Date, seq: UInt64? = nil) -> ChatMessage {
        let question = helper.question ?? TendLine.needYou.text
        let key: String
        if let since = helper.questionSince {
            key = "q" + turnKey(question, stamp: since)
        } else if let seq {
            key = "\(question.stableHash)-s\(seq)"
        } else {
            key = turnKey(question, stamp: helper.responseStamp)
        }
        var message = ChatMessage(id: "ask-\(helper.id)-\(key)", author: .helper(helper.id), text: question, at: now, kind: .question(options: options(in: question)), attachments: Attachment.found(in: question), thread: helper.id)
        if helper.question == nil { message.line = .needYou }
        return message
    }

    /// Whether `helper`'s last response is an answer the last look did not
    /// have: other text, or the same text from a later turn ("Done." again),
    /// told apart by the dashboard's stamp. Older dashboards send no stamp,
    /// and a look kept from an older app has none: then only the text counts,
    /// so a kept chat does not get its last answer again.
    static func isNewAnswer(_ helper: Helper, before: Helper) -> Bool {
        guard let response = helper.lastResponse else { return false }
        if response != before.lastResponse { return true }
        if let stamp = helper.responseStamp, let was = before.responseStamp { return stamp > was }
        return false
    }

    /// The answer says nothing but the question it is asking ("Ship it?"):
    /// the ask shows it, so the thread need not show the same words twice.
    /// An answer with more to it than the question is kept.
    static func isOnlyTheQuestion(_ helper: Helper, response: String) -> Bool {
        guard let question = helper.question else { return false }
        return response.trimmingCharacters(in: .whitespacesAndNewlines) == question.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// The text's hash, plus the dashboard's stamp when it sends one: the
    /// same words from another turn are another message, not a duplicate
    /// the chat drops. Without a stamp, the id every older chat kept.
    private static func turnKey(_ text: String, stamp: Date?) -> String {
        guard let stamp else { return text.stableHash }
        return "\(text.stableHash)-\(Int64((stamp.timeIntervalSince1970 * 1000).rounded()))"
    }

    /// Keyed by the dashboard's stamp when it sends one (the same id a
    /// snapshot gives that turn); a replayed event without one by its seq,
    /// so the same words in two turns stay two messages; a snapshot without
    /// one that saw other words before by `change`.
    private static func answer(_ helper: Helper, response: String, at: Date, seq: UInt64? = nil, change: String? = nil) -> ChatMessage {
        var key: String?
        if helper.responseStamp == nil {
            if let seq {
                key = "\(response.stableHash)-s\(seq)"
            } else if let change {
                key = "\(response.stableHash)-\(change)"
            }
        }
        return ChatMessage(id: "re-\(helper.id)-\(key ?? turnKey(response, stamp: helper.responseStamp))", author: .helper(helper.id), text: response, at: at, attachments: Attachment.found(in: response), thread: helper.id)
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
