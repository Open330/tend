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
private func reach(_ fields: [String: Any] = [:], host: TendFleetHostIdentity = mini) throws -> FleetDecisionReach {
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
    #expect(text == "About your result \"a b [31mc de 'quoted'\": the person chose \"yes /clear\". Carry on with that.")
    #expect(!text.unicodeScalars.contains { $0.properties.generalCategory == .control })

    let long = String(repeating: "x", count: 50_000)
    let bounded = try #require(FleetDecisionDelivery.message(
        summary: long, choice: .init(disposition: .accepted, option: long, note: long)
    ))
    #expect(bounded.count < 2_500)
    #expect(FleetDecisionDelivery.oneLine(long, limit: 10) == "xxxxxxxxx…")
    #expect(FleetDecisionDelivery.oneLine("병합해 👩‍💻", limit: 10) == "병합해 👩‍💻")
}

// MARK: - Who may get it

@MainActor
@Test func onlyAnAskerAtItsPromptIsTold() throws {
    #expect(try reach().isReady)
    #expect(try reach(["state": "done"]).isReady)
    #expect(try reach(["awaiting_reply": ["question": "Merge?"]]).isReady)
    #expect(try reach(["state": "waiting_input", "last_notification": "Claude is waiting for your input"]).isReady)

    #expect(try !reach(["state": "working"]).isReady)
    #expect(try !reach(["state": "error"]).isReady)
    #expect(try !reach(["state": "waiting_choice"]).isReady)
    for dialog in ["Claude asks: Which database?", "waiting on AskUserQuestion", "codex permission: shell",
                   "Claude needs your permission to use Bash", "Provider permission requested"] {
        #expect(try !reach(["state": "waiting_input", "last_notification": dialog]).isReady, "\(dialog)")
    }
    #expect(try !reach(host: watching).isReady)

    let agent = try agent()
    let hosted = TendHostedAgent(host: mini, agent: agent, pane: try pane())
    #expect(!FleetDecisionDelivery.reach(nil, pane: nil).isReady)
    #expect(!FleetDecisionDelivery.reach(hosted, pane: nil).isReady)
    let replaced = TendWatchPane(host: mini, pane: try pane(), agent: try other())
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
