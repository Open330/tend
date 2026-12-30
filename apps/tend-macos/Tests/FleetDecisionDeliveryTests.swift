import Foundation
import Testing
@testable import Tend

private let mini = TendFleetHostIdentity(alias: "mini", local: false, state: "online", mode: "control")
private let watching = TendFleetHostIdentity(alias: "mini", local: false, state: "online", mode: "observe")
private let thisMac = TendFleetHostIdentity(alias: "local", local: true, state: "online", mode: "local")

private func agent(_ fields: [String: Any] = [:], session: String = "s1") throws -> TendAgent {
    var object: [String: Any] = ["kind": "claude_code", "agent_session_id": session, "state": "idle", "state_entered_at": "2026-12-30T01:00:00Z"]
    object.merge(fields) { _, new in new }
    return try JSONDecoder().decode(TendAgent.self, from: JSONSerialization.data(withJSONObject: object))
}

private func pane(_ id: String = "%1") throws -> TendPaneInfo {
    let object: [String: Any] = [
        "pane_id": id, "session_id": "$1", "session": "work", "window_id": "@1", "window_name": "w",
        "window_index": "0", "pane_index": "0", "current_command": "claude", "title": "",
        "current_path": "/Users/me/src/shop", "workspace_id": "shop", "work_id": "proration",
    ]
    return try JSONDecoder().decode(TendPaneInfo.self, from: JSONSerialization.data(withJSONObject: object))
}

private func review(generation: Int = 1, work: String? = "proration") throws -> FleetDecision {
    var target: [String: Any] = ["kind": work == nil ? "session" : "work", "workspace": "shop"]
    target["work"] = work
    let object: [String: Any] = [
        "id": "rv_1", "target": target, "generation": generation, "summary": "Merge the proration fix?",
        "requested_at": "2026-12-30T01:00:00Z", "requested_by": ["kind": "agent", "label": "impl"],
    ]
    let item = try JSONDecoder().decode(TendReviewItem.self, from: JSONSerialization.data(withJSONObject: object))
    return FleetDecision(review: item, host: thisMac)
}

@MainActor
private func reach(_ fields: [String: Any] = [:], host: TendFleetHostIdentity = thisMac) throws -> FleetDecisionReach {
    let agent = try agent(fields)
    let pane = try pane()
    return FleetDecisionDelivery.reach(
        TendHostedAgent(host: host, agent: agent, pane: pane),
        pane: TendWatchPane(host: host, pane: pane, agent: agent)
    )
}

@MainActor
private func recipient() throws -> FleetDecisionRecipient {
    guard case .ready(let recipient) = try reach() else { throw CocoaError(.featureUnsupported) }
    return recipient
}

// MARK: - The message

@Test func theAskerIsToldTheChoiceInOneLine() {
    func said(_ choice: FleetReviewChoice) -> String? { FleetDecisionDelivery.message(summary: "Proration fix", choice: choice) }
    #expect(said(.init(disposition: .accepted, option: "merge"))
        == "About your result \"Proration fix\": the person chose \"merge\". Carry on with that.")
    #expect(said(.init(disposition: .accepted, option: "merge", note: " after 5pm\n"))
        == "About your result \"Proration fix\": the person chose \"merge\". Note: after 5pm. Carry on with that.")
    #expect(said(.init(disposition: .acceptIncomplete, note: "Looks right."))
        == "About your result \"Proration fix\": the person accepted it. Note: Looks right. Carry on with that.")
    #expect(said(.init(disposition: .returned, note: "add a test"))
        == "The person returned your result \"Proration fix\" for changes: add a test")
    #expect(said(.init(disposition: .returned)) == "The person returned your result \"Proration fix\" for changes.")
    // Nothing to tell.
    #expect(said(.init(disposition: .accepted)) == nil)
    #expect(said(.init(disposition: .accepted, note: " \n ")) == nil)
    #expect(said(.init(disposition: .withdrawn, option: "merge", note: "x")) == nil)
}

@Test func agentTextCannotBreakOutOfTheMessage() throws {
    let text = try #require(FleetDecisionDelivery.message(
        summary: "a\r\nb\u{1B}[31mc\u{2028}d\u{202E}e \"quoted\"\u{0}",
        choice: .init(disposition: .accepted, option: "yes\n/clear")
    ))
    #expect(text == "About your result “a  b [31mc de \"quoted\" ”: the person chose \"yes /clear\". Carry on with that.")
    #expect(!text.unicodeScalars.contains { $0.properties.generalCategory == .control })

    // Options that differ in their quotes or spaces stay different.
    let options = ["echo \"$HOME\"", "echo '$HOME'", "echo 'a  b'", "echo 'a b'"]
    let messages = options.compactMap {
        FleetDecisionDelivery.message(summary: "s", choice: .init(disposition: .accepted, option: $0))
    }
    #expect(Set(messages).count == options.count && zip(messages, options).allSatisfy { $0.contains($1) })

    let long = String(repeating: "x", count: 50_000)
    let bounded = try #require(FleetDecisionDelivery.message(
        summary: long, choice: .init(disposition: .accepted, option: long, note: long)
    ))
    #expect(bounded.count < 2_800)
    // Two options that differ only at their end stay apart.
    let option = String(repeating: "deploy ", count: 60)
    let said = ["east", "west"].map { FleetDecisionDelivery.message(summary: "s", choice: .init(disposition: .accepted, option: option + $0)) }
    #expect(said[0]?.contains("east") == true && said[1]?.contains("west") == true)
    #expect(FleetDecisionDelivery.oneLine(long, limit: 10) == "xxxxxxxxx…")
    #expect(FleetDecisionDelivery.oneLine("병합해 👩‍💻", limit: 10) == "병합해 👩‍💻")
}

// MARK: - Who may get it

@MainActor
@Test func onlyAnAskerAtItsPromptIsTold() throws {
    #expect(try reach().isReady)
    #expect(try reach(["awaiting_reply": ["question": "Merge?"]]).isReady)

    // tendd types only at an idle agent.
    #expect(try !reach(["state": "done"]).isReady)
    #expect(try !reach(["state": "waiting_input", "last_notification": "Claude is waiting for your input"]).isReady)
    #expect(try !reach(["state": "working"]).isReady)
    #expect(try !reach(["state": "error"]).isReady)
    #expect(try !reach(["state": "waiting_choice"]).isReady)
    for dialog in ["Claude asks: Which database?", "waiting on AskUserQuestion", "codex permission: shell",
                   "Claude needs your permission to use Bash", "Provider permission requested"] {
        #expect(try !reach(["state": "waiting_input", "last_notification": dialog]).isReady, "\(dialog)")
    }
    #expect(try !reach(host: watching).isReady)
    #expect(try !reach(host: mini).isReady, "only this Mac's tendd checks as it types")

    let agent = try agent()
    let hosted = TendHostedAgent(host: thisMac, agent: agent, pane: try pane())
    #expect(!FleetDecisionDelivery.reach(nil, pane: nil).isReady)
    #expect(!FleetDecisionDelivery.reach(hosted, pane: nil).isReady)
    let replaced = TendWatchPane(host: thisMac, pane: try pane(), agent: try other())
    #expect(!FleetDecisionDelivery.reach(hosted, pane: replaced).isReady)
}

private func other() throws -> TendAgent { try agent(session: "s2") }

@MainActor
@Test func theTargetIsTheOneTheComposerOpenedWith() throws {
    let opened = try reach()
    let answered = try reach(["state_entered_at": "2026-12-30T02:00:00Z"])
    let working = try reach(["state": "working"])
    #expect(FleetDecisionReach.current(opened: opened, now: opened).isReady)
    #expect(!FleetDecisionReach.current(opened: opened, now: answered).isReady)
    #expect(FleetDecisionReach.current(opened: opened, now: working) == working)
    #expect(FleetDecisionReach.current(opened: working, now: opened) == working, "the card said it would only record")

    let drafts = FleetDecisionDrafts()
    let draft = drafts.row(for: "a")
    draft.capture(opened)
    #expect(draft.reach == opened)
    draft.update("")
    #expect(draft.isOpen)
    draft.capture(answered)
    #expect(draft.reach == opened, "an open composer keeps its target")
}

// MARK: - One record, one send

@MainActor
@Test func aRetryAfterAFailedRecordSendsOnce() async throws {
    let feed = FleetDecisionFeed()
    let decision = try review()
    let recipient = try recipient()
    let choice = FleetReviewChoice(disposition: .accepted, option: "merge", reach: .ready(recipient))
    var records = 0
    var sent: [String] = []
    func settle(recording: Bool) async -> Bool {
        await feed.settle(decision, choice, record: { records += 1; return recording }, tell: { text, to in
            #expect(to == recipient)
            sent.append(text)
        })
    }
    #expect(await !settle(recording: false))
    #expect(sent.isEmpty && feed.outcomes.isEmpty)
    #expect(await settle(recording: true))
    #expect(sent.count == 1)
    #expect(feed.outcomes.map(\.sent) == [true])
    // A card still on screen neither records nor sends again.
    #expect(await !settle(recording: true))
    #expect(records == 2 && sent.count == 1)
    #expect(feed.failures[decision.id] != nil)
}

@MainActor
@Test func aFailedSendIsSaidAndNotRepeated() async throws {
    let feed = FleetDecisionFeed()
    let decision = try review()
    let choice = FleetReviewChoice(disposition: .returned, note: "add a test", reach: .ready(try recipient()))
    var records = 0
    var sends = 0
    for _ in 0..<2 {
        _ = await feed.settle(decision, choice, record: { records += 1; return true }, tell: { _, _ in
            sends += 1
            throw TendIPCError.server("gone")
        })
    }
    #expect(records == 1 && sends == 1)
    let outcome = try #require(feed.outcomes.first)
    #expect(!outcome.sent && outcome.name == "claude")
    // Filed again after the return: a new round, decided like the first.
    let again = try review(generation: 2)
    #expect(await feed.settle(again, choice, record: { true }, tell: { _, _ in sends += 1 }))
    #expect(sends == 2)
    #expect(feed.outcomes.map(\.sent) == [true])
    feed.dismissOutcome(again.id)
    #expect(feed.outcomes.isEmpty)
}

@MainActor
@Test func nothingIsSentWithoutWordsOrToOneThatCannotTakeThem() async throws {
    let ready = FleetDecisionReach.ready(try recipient())
    for choice in [FleetReviewChoice(disposition: .accepted, reach: ready), .init(disposition: .withdrawn, reach: ready)] {
        let feed = FleetDecisionFeed()
        #expect(await feed.settle(try review(), choice, record: { true }, tell: { _, _ in Issue.record("sent") }))
        #expect(feed.outcomes.isEmpty)
    }
    let feed = FleetDecisionFeed()
    let away = FleetReviewChoice(disposition: .accepted, option: "merge", reach: .away("It is working."))
    #expect(await feed.settle(try review(), away, record: { true }, tell: { _, _ in Issue.record("sent") }))
    #expect(feed.outcomes.first?.problem == "It is working.")
}

@Test func undeliveredOutcomesStayAndAreBounded() {
    func outcome(_ id: String, _ problem: String?) -> FleetDecisionOutcome {
        .init(id: id, name: "claude", agentID: nil, title: id, problem: problem)
    }
    var list = FleetDecisionOutcome.adding(outcome("a", "gone"), to: [outcome("old", nil)])
    #expect(list.map(\.id) == ["a"])
    for index in 0..<9 { list = FleetDecisionOutcome.adding(outcome("n\(index)", "gone"), to: list) }
    #expect(list.count == 5 && list.first?.id == "n8")
}

@Test func theCardSaysWhatPressingDoes() throws {
    func caption(_ ready: Bool, _ returning: Bool = false, close: Bool = false) -> String {
        FleetDecisionDelivery.caption(name: "claude", isReady: ready, returning: returning, mayClose: close)
    }
    #expect(caption(true) == "claude gets your choice as its next instruction. Tend itself merges nothing.")
    #expect(caption(false) == "claude can't take this now. Tend only records your choice.")
    #expect(caption(false, close: true).hasSuffix("This may close the task."))
    #expect(!caption(true, true, close: true).contains("close"))
    #expect(FleetDecisionDelivery.mayCloseTask(try review()))
    #expect(!FleetDecisionDelivery.mayCloseTask(try review(work: nil)))
}

// MARK: - Notices

@Test func hookNoticesReadAsWords() throws {
    #expect(FleetBoard.noticeWords("waiting on AskUserQuestion") == "Asks you to choose")
    #expect(FleetBoard.noticeWords("codex permission: shell") == "Asks for permission: shell")
    #expect(FleetBoard.noticeWords("codex permission:") == "Asks for permission")
    #expect(FleetBoard.noticeWords("Claude asks: Which database?") == "Claude asks: Which database?")
    let asking = try agent(["state": "waiting_input", "last_notification": "codex permission: shell"])
    #expect(FleetBoard.question(for: asking, now: .now) == "Asks for permission: shell")
    #expect(asking.shownNotice == "Asks for permission: shell")
    #expect(InboxAgentRequestCard.waitingText(asking) == "Asks for permission: shell")
    #expect(asking.currentNotice == "codex permission: shell", "the checks keep reading the hook's own text")
}

@MainActor
@Test func aChoiceHidesTheMessageBox() throws {
    func isChoice(_ fields: [String: Any], line: String? = nil) throws -> Bool {
        FleetScreenQuestion.isChoice(TendHostedAgent(host: mini, agent: try agent(fields), pane: try pane()), screenLine: line)
    }
    #expect(try isChoice(["state": "waiting_choice"]))
    #expect(try isChoice(["state": "waiting_input", "last_notification": "codex permission: shell"]))
    #expect(try isChoice(["state": "waiting_input"], line: "Which database?"))
    #expect(try !isChoice(["state": "waiting_input", "last_notification": "Where should it live?"]))
    #expect(try !isChoice([:]))
}

@Test func theMenuCountsTasksOnlyWhenThereAreAny() {
    #expect(TendMenuBarAgentOrder.footer(agents: 19, tasks: 0) == "19 agents")
    #expect(TendMenuBarAgentOrder.footer(agents: 19, tasks: 2) == "19 agents · 2 tasks")
}

// MARK: - What tendd checks

/// A tendd that answers `send_prompt` and `review_dispose*` with `answer`,
/// and keeps what it was asked.
private final class StandInDaemon: @unchecked Sendable {
    private let lock = NSLock()
    private var kept: [[String: Any]] = []
    let capabilities: [String]
    let answer: [String: Any]

    init(capabilities: [String] = ["decision_submission_v1", "send_prompt_state_gate_v1"], answer: [String: Any]) {
        self.capabilities = capabilities
        self.answer = answer
    }

    var requests: [[String: Any]] { lock.withLock { kept } }

    func client() async throws -> TendIPCClient {
        let client = TendIPCClient(socketPath: "/tmp/tend-decision-\(UUID().uuidString).sock") { [self] _, payload in
            let object = try #require(JSONSerialization.jsonObject(with: payload) as? [String: Any])
            if object["kind"] as? String == "hello" {
                return try JSONSerialization.data(withJSONObject: [
                    "ok": true, "min_protocol": 1, "max_protocol": 6,
                    "capabilities": ["session_bytes_v1", "session_attachment_identity_v1", "work_control_v1"] + capabilities,
                ] as [String: Any])
            }
            lock.withLock { kept.append(object) }
            return try JSONSerialization.data(withJSONObject: answer)
        }
        try await client.hello()
        return client
    }
}

@Test func theWordsAreForOneSessionAtItsPrompt() async throws {
    let daemon = StandInDaemon(answer: ["ok": true, "sent": true, "submitted": true])
    let client = try await daemon.client()
    #expect(try await client.sendIfAtPrompt(pane: pane(), session: "s1", text: "go"))
    let request = try #require(daemon.requests.first)
    #expect(request["kind"] as? String == "send_prompt")
    #expect(request["session_id"] as? String == "s1")
    #expect(request["pane"] as? String == "%1")
    #expect(request["socket"] as? String == "default")
    #expect(request["force"] as? Bool == false)
    #expect(request["submit"] as? Bool == true)

    let typed = try await StandInDaemon(answer: ["ok": true, "sent": true, "submitted": false]).client()
    #expect(try await !typed.sendIfAtPrompt(pane: pane(), session: "s1", text: "go"), "typed, Return not taken")

    let older = StandInDaemon(capabilities: ["decision_submission_v1"], answer: ["ok": true, "sent": true, "submitted": true])
    let old = try await older.client()
    await #expect(throws: (any Error).self) { _ = try await old.sendIfAtPrompt(pane: pane(), session: "s1", text: "go") }
    #expect(older.requests.isEmpty, "a tendd that cannot check is not asked to type")
}

@Test func aDecisionNamesItsRoundAndItsKey() async throws {
    let key = UUID()
    let daemon = StandInDaemon(answer: ["ok": true])
    _ = try await daemon.client().decideReview(id: "rv_1", generation: 3, key: key, disposition: .accepted, note: "merge")
    let request = try #require(daemon.requests.first)
    #expect(request["kind"] as? String == "review_dispose_submitted")
    #expect(request["generation"] as? Int == 3)
    #expect((request["submission"] as? [String: Any])?["key"] as? String == key.uuidString.lowercased())

    let older = StandInDaemon(capabilities: [], answer: ["ok": true])
    _ = try await older.client().decideReview(id: "rv_1", generation: 3, key: key, disposition: .accepted, note: nil)
    #expect(older.requests.first?["kind"] as? String == "review_dispose")
    #expect(older.requests.first?["submission"] == nil)

    let refused = try await StandInDaemon(answer: ["ok": false, "error": "already decided"]).client()
    await #expect(throws: (any Error).self) {
        _ = try await refused.decideReview(id: "rv_1", generation: 1, key: key, disposition: .accepted, note: "merge")
    }
}

@MainActor
@Test func aRetryIsTheSameDecisionAndAnotherChoiceIsNot() throws {
    let feed = FleetDecisionFeed()
    func key(_ option: String, generation: Int = 1) throws -> UUID {
        let decision = try review(generation: generation)
        guard case .review(let item) = decision.source else { throw CocoaError(.featureUnsupported) }
        return feed.submissionKey(decision, item, .init(disposition: .accepted, option: option))
    }
    let first = try key("merge")
    #expect(try key("merge") == first)
    #expect(try key("hold") != first)
    #expect(try key("merge", generation: 2) != first)
}

@Test func aFailedSendSaysWhetherAnythingWasTyped() {
    func said(_ error: TendIPCError) -> String { FleetDecisionDelivery.problem(error) }
    #expect(said(.server("target_not_idle: %1 is working")) == FleetDecisionDelivery.movedOn)
    #expect(said(.server("session mismatch: unknown pane %1 for the requested session")) == FleetDecisionDelivery.movedOn)
    #expect(said(.server("send_text failed after the text was sent to the pane; it may have been typed")) == FleetDecisionDelivery.unknown)
    #expect(said(.posix(operation: "read", code: EAGAIN)) == FleetDecisionDelivery.unknown)
    #expect(said(.emptyResponse) == FleetDecisionDelivery.unknown)
    #expect(said(.posix(operation: "connect", code: ECONNREFUSED)) != FleetDecisionDelivery.unknown)
}

@Test func aResultOfALaunchedTaskKeepsItsAsker() throws {
    var object: [String: Any] = [
        "id": "rv_2", "target": ["kind": "work", "workspace": "shop", "work": "proration"], "generation": 1,
        "summary": "Done", "requested_by": ["kind": "agent"],
        "bound_by_launch": ["launch_id": "l1", "session_id": "s1", "work": ["workspace_id": "shop", "work_id": "proration"]],
    ]
    func asker() throws -> String? {
        let item = try JSONDecoder().decode(TendReviewItem.self, from: JSONSerialization.data(withJSONObject: object))
        return FleetDecision(review: item, host: thisMac).askerSessionID
    }
    #expect(try asker() == "s1")
    object["bound_by_launch"] = nil
    #expect(try asker() == nil)
}

@Test func wordsNeverGoIntoAChoiceOnScreen() {
    let options = "Which database?\n\n  1. Postgres\n  2. SQLite\n"
    let rule = String(repeating: "─", count: 30)
    // No cursor to see, or the cursor on a row of the dialog's own.
    #expect(FleetChoiceDialog.blocksWords(options))
    #expect(FleetChoiceDialog.blocksWords(options + "\nEnter to select · Esc to cancel"))
    #expect(FleetChoiceDialog.blocksWords("Which?\n❯ 1. A\n  2. B"))
    #expect(FleetChoiceDialog.blocksWords("Which?\n  1. [ ] A\n  2. [x] B\n❯ Submit"))
    #expect(FleetChoiceDialog.blocksWords("Which?\n\n  1. A\n  2. B\n\n› Add notes"))
    #expect(FleetChoiceDialog.blocksWords("  2. B\n  3. C"), "scrolled past its first option")
    // A list the agent already said, over its input field.
    #expect(!FleetChoiceDialog.blocksWords("Done:\n  1. A\n  2. B\n\n\(rule)\n❯ \n\(rule)\n  ? for shortcuts"))
    #expect(!FleetChoiceDialog.blocksWords("Done:\n  1. A\n  2. B\n\n\(rule)\n❯\u{A0}Try \"fix lint\"\n\(rule)"))
    #expect(!FleetChoiceDialog.blocksWords("Done:\n  1. A\n  2. B\n\n› Ask Codex to do anything\n\n  gpt-5"))
    #expect(!FleetChoiceDialog.blocksWords("All tests pass.\n\n❯ "))
    #expect(FleetChoiceDialog.open(options) != nil)
    #expect(FleetChoiceDialog.open(options + "\n❯ ") == nil)
}
