import Foundation
import Testing
@testable import Tend

@Suite struct FleetHomeFocusTests {
    @Test func theShownItemStaysWhileItWaits() {
        #expect(FleetFocusSelection.next(current: "b", old: ["a", "b", "c"], new: ["b", "c"]) == "b")
        #expect(FleetFocusSelection.next(current: nil, old: [], new: ["a", "b"]) == "a")
    }

    @Test func anAnsweredItemGivesWayToTheOneAfterIt() {
        #expect(FleetFocusSelection.next(current: "b", old: ["a", "b", "c"], new: ["a", "c"]) == "c")
        // The one after it went too, and the last one falls back to the first.
        #expect(FleetFocusSelection.next(current: "b", old: ["a", "b", "c", "d"], new: ["a", "d"]) == "d")
        #expect(FleetFocusSelection.next(current: "c", old: ["a", "b", "c"], new: ["a", "b"]) == "a")
        #expect(FleetFocusSelection.next(current: "a", old: ["a"], new: []) == nil)
    }

    @Test func aUnitPickedOutsideTheListStays() {
        #expect(FleetFocusSelection.next(current: "running", old: ["a"], new: ["a", "b"]) == "running")
    }

    @Test func nextGoesRoundAndStopsAtOne() {
        #expect(FleetFocusSelection.following("a", in: ["a", "b"]) == "b")
        #expect(FleetFocusSelection.following("b", in: ["a", "b"]) == "a")
        #expect(FleetFocusSelection.following("a", in: ["a"]) == nil)
        #expect(FleetFocusSelection.following("other", in: ["a", "b"]) == "a")
        #expect(FleetFocusSelection.following(nil, in: []) == nil)
    }

    @Test func theScreensQuestionIsOneLine() throws {
        let ask = try #require(FleetChoiceDialog.parse("""
        › rotate the JWT signing keys

        ────────────────────────
          ? Which environments should rotate first?

           ❯ 1. staging, then prod on approval
             2. all environments at once
        """))
        #expect(FleetScreenQuestion.line(ask) == "Which environments should rotate first?")
        let command = try #require(FleetChoiceDialog.parse("""
          Would you like to run the following command?

          $ npx pod-install ios

        › 1. Yes, proceed (y)
          2. No, and tell Codex what to do differently (esc)
        """))
        #expect(FleetScreenQuestion.line(command) == "Would you like to run the following command? npx pod-install ios")
        let narrow = try #require(FleetChoiceDialog.parse("""
          Would you like to make the following
          edits?

          Destination: orders.sql

        › 1. Yes, proceed (y)
          2. No, and tell Codex what to do
             differently (esc)
        """))
        #expect(FleetScreenQuestion.line(narrow) == "Would you like to make the following edits?")
    }

    /// A permission is compared by all that is above its options: what it
    /// runs can start far above, past a gap, or quote a dialog's words.
    @Test func aRequestIsTheSameOnlyWithTheSameScreenAboveIt() throws {
        func dialog(_ first: String, cursor: Int = 1, end: String = "Esc to cancel · Tab to amend") throws -> FleetChoiceDialog {
            let lines = ["  Bash command", "", "    \(first)", "", "", "  Would you like to continue?"]
                + (1...80).map { "    echo step \($0)" }
                + ["", "  Do you want to proceed?", cursor == 1 ? "  ❯ 1. Yes" : "    1. Yes", cursor == 2 ? "  ❯ 2. No" : "    2. No", "", "  \(end)"]
            return try #require(FleetChoiceDialog.open(lines.joined(separator: "\n")))
        }
        let shown = try dialog("rm -rf build")
        #expect(shown.isSameRequest(as: try dialog("rm -rf build")))
        #expect(shown.isSameRequest(as: try dialog("rm -rf build", cursor: 2), moved: true), "only the cursor moved")
        #expect(!shown.isSameRequest(as: try dialog("rm -rf build", cursor: 2)), "and not by Tend")
        #expect(!shown.isSameRequest(as: try dialog("rm -rf /", cursor: 2), moved: true))
        #expect(!shown.isSameRequest(as: try dialog("rm -rf /")))
        let greek = "echo ok\u{37E} rm -rf build", shell = "echo ok; rm -rf build"
        #expect(!(try dialog(greek).isSameRequest(as: try dialog(shell))))
        #expect(!(try dialog(greek).isSameRequest(as: try dialog(shell, cursor: 2), moved: true)))
        // A running tool's mark blinks, and a narrow pane wraps the option
        // under the cursor its own way.
        func narrow(_ mark: String, _ options: String) throws -> FleetChoiceDialog {
            try #require(FleetChoiceDialog.open("\(mark) Applying\n\nmake migrate-test\nProceed?\n\(options)\n\nEsc to cancel"))
        }
        #expect(try narrow("●", "❯ 1. Yes\n  2. Always: make\n     migrate-test").isSameRequest(
            as: try narrow(" ", "  1. Yes\n❯ 2. Always: make\n                migrate-\n                test"), moved: true))
        #expect(!(try narrow("●", "❯ 1. Yes\n  2. Always: git log *").isSameRequest(as: try narrow("●", "❯ 1. Yes\n  2. Always: git log*"), moved: true)))
        // Before any key, a line broken elsewhere is another screen.
        #expect(!(try narrow("●", "❯ 1. Yes\n  2. Always: git log\n     *").isSameRequest(as: try narrow("●", "❯ 1. Yes\n  2. Always: git log*"))))
        // One more line of options scrolls one line off a full pane's top.
        func scrolled(_ top: String, _ options: String) throws -> FleetChoiceDialog {
            try #require(FleetChoiceDialog.open("\(top)make migrate-test\nProceed?\n\(options)\n\nEsc to cancel"))
        }
        let full = try scrolled("one\ntwo\n", "❯ 1. Yes\n  2. Always: make test")
        #expect(full.isSameRequest(as: try scrolled("two\n", "  1. Yes\n❯ 2. Always: make\n                test"), moved: true))
        #expect(!full.isSameRequest(as: try scrolled("two\n", "  1. Yes\n❯ 2. Always: make test"), moved: true), "nothing pushed it off")
        #expect(!full.isSameRequest(as: try scrolled("", "  1. Yes\n❯ 2. Always: make\n                test"), moved: true))
        #expect(!full.isSameRequest(as: try scrolled("two\n", "❯ 1. Yes\n  2. Always: make\n     test")), "Tend moved nothing")
        // So is every line under the last option, however many there are.
        let long = "\n     one\n     two\n     three\n     "
        func under(_ last: String, cursor: Int = 1) throws -> FleetChoiceDialog {
            let rows = cursor == 1 ? "❯ 1. Yes\n  2. No" : "  1. Yes\n❯ 2. No"
            return try #require(FleetChoiceDialog.open("Proceed?\n\(rows)\(long)\(last)\n\nEsc to cancel"))
        }
        #expect(try under("Allow deletion?").isSameRequest(as: try under("Allow deletion?", cursor: 2), moved: true))
        #expect(!(try under("Allow deletion?").isSameRequest(as: try under("Allow deployment?"))))
        // Options followed by another prompt were quoted, not asked.
        for end in ["Allow this edit? (y/n)", "Description: Allow this edit? (y/n)", "Press Enter to allow deletion",
                    "Press enter to confirm", "Esc to cancel · Enter to delete", "Esc to cancel, or type yes"] {
            let quoted = try dialog("ls", end: end)
            #expect(!quoted.endsInHints, "\(end)")
            #expect(!quoted.isSameRequest(as: quoted), "\(end)")
        }
        for end in ["Esc to cancel", "tab to amend · esc to cancel", "Press enter to confirm or esc to go back",
                    "Esc to cancel · Tab to amend · ctrl+e to explain"] {
            #expect(try dialog("ls", end: end).endsInHints, "\(end)")
        }
    }
}

private extension FleetDecisionFeed {
    /// A read that began and was answered with no other in between.
    func take(_ summary: FleetTurnSummary?, asked: Date) {
        ingestTurn(summary, asked: asked, read: beginTurnRead())
    }
}

// A unit that just asked, before tendd was asked again how it files what
// waits. The units and that answer reach Home apart.
@Suite @MainActor struct FleetUnreadTurnTests {
    private let id = "agent:coder"

    private func unit(_ lane: FleetLane) -> FleetWork {
        FleetWork(source: .agent("coder"), title: "u", repo: nil, lane: lane, stages: [], headline: "", since: nil,
                  agents: [], focus: nil, handledLimit: false)
    }

    private func turn(_ lanes: [String: String]) throws -> FleetTurnSummary {
        let cards = lanes.mapValues { ["lane": $0, "revision": "r"] }
        return try JSONDecoder().decode(FleetTurnSummary.self, from: JSONSerialization.data(withJSONObject: [
            "counts": ["your_turn": lanes.values.filter { $0 == "needs_you" }.count, "coverage": "complete", "cant_answer": 0],
            "cards": cards,
        ]))
    }

    /// A feed whose last turn was read while the unit worked; it asks at `t`.
    private func asked(at t: Date) throws -> (FleetDecisionFeed, FleetWork) {
        let feed = FleetDecisionFeed()
        feed.noteUnits([unit(.running)], at: t.addingTimeInterval(-4))
        feed.take(try turn([:]), asked: t.addingTimeInterval(-3))
        feed.noteUnits([unit(.needsYou)], at: t)
        return (feed, unit(.needsYou))
    }

    @Test func aUnitThatJustAskedIsListedBeforeTheNextRead() throws {
        let t = Date(timeIntervalSince1970: 1_800_000_000)
        let (feed, work) = try asked(at: t)
        #expect(work.id == id)
        #expect(feed.showsInYourTurn(work, decisions: []))
        // An answer from tendd's board of a moment before does not know it.
        feed.take(try turn([:]), asked: t.addingTimeInterval(1))
        #expect(feed.showsInYourTurn(work, decisions: []))
        // The heartbeats in between change nothing.
        feed.noteUnits([work], at: t.addingTimeInterval(2))
        #expect(feed.isUnread(id))
        feed.take(try turn([id: "needs_you"]), asked: t.addingTimeInterval(3))
        #expect(feed.showsInYourTurn(work, decisions: []) && !feed.isUnread(id))
    }

    @Test(arguments: ["deferred", "needs_account", "waiting_on_you", "dismissed", "fyi"])
    func aUnitFiledElsewhereStaysOffTheList(lane: String) throws {
        let t = Date(timeIntervalSince1970: 1_800_000_000)
        let (feed, work) = try asked(at: t)
        feed.take(try turn([id: lane]), asked: t.addingTimeInterval(1))
        #expect(!feed.showsInYourTurn(work, decisions: []) && !feed.isUnread(id))
    }

    @Test func aUnitTenddLeavesOutLeavesTheList() throws {
        let t = Date(timeIntervalSince1970: 1_800_000_000)
        let (feed, work) = try asked(at: t)
        feed.take(try turn([:]), asked: t.addingTimeInterval(FleetTurnArrivals.settle))
        #expect(!feed.showsInYourTurn(work, decisions: []))
        // It stays out while it waits, and is new again when it asks again.
        feed.noteUnits([work], at: t.addingTimeInterval(5))
        #expect(!feed.showsInYourTurn(work, decisions: []))
        feed.noteUnits([unit(.running)], at: t.addingTimeInterval(6))
        feed.noteUnits([work], at: t.addingTimeInterval(7))
        #expect(feed.showsInYourTurn(work, decisions: []))
    }

    @Test func whatWaitedBeforeTheFirstReadIsTenddsToFile() throws {
        let t = Date(timeIntervalSince1970: 1_800_000_000)
        let feed = FleetDecisionFeed()
        feed.noteUnits([unit(.needsYou)], at: t)
        #expect(feed.showsInYourTurn(unit(.needsYou), decisions: []), "no answer yet: everything that waits shows")
        // The first units may come with a question newer than the first read.
        feed.take(try turn([:]), asked: t)
        #expect(feed.showsInYourTurn(unit(.needsYou), decisions: []))
        feed.take(try turn([:]), asked: t.addingTimeInterval(FleetTurnArrivals.settle))
        #expect(!feed.showsInYourTurn(unit(.needsYou), decisions: []))
        // A failed read shows everything again.
        feed.take(nil, asked: t.addingTimeInterval(5))
        #expect(feed.showsInYourTurn(unit(.needsYou), decisions: []))
    }

    @Test func aWaitThatAShownDecisionAsksAboutIsNotASecondItem() throws {
        let t = Date(timeIntervalSince1970: 1_800_000_000)
        let feed = FleetDecisionFeed()
        feed.take(try turn([:]), asked: t)
        let agent = try JSONDecoder().decode(TendAgent.self, from: JSONSerialization.data(withJSONObject: [
            "cwd": "/src", "kind": "codex", "agent_session_id": "coder", "pane": "%1", "state": "waiting_input",
            "awaiting_reply": ["question": "Which way?", "since": "2026-11-16T01:00:00Z"],
        ]))
        let host = TendFleetHostIdentity(alias: "local", local: true, state: "online", mode: "control")
        let hosted = TendHostedAgent(host: host, agent: agent, pane: nil)
        var work = unit(.needsYou)
        work.focus = hosted
        feed.noteUnits([unit(.running)], at: t)
        feed.noteUnits([work], at: t.addingTimeInterval(1))
        let entry = try JSONDecoder().decode(TendHumanRequestEntry.self, from: JSONSerialization.data(withJSONObject: [
            "request_id": "q", "body": "Which way?", "from_session_id": "coder", "from_pane": "%1",
            "created_at": "2026-11-16T01:00:00Z",
        ]))
        var decision = FleetDecision(humanRequest: entry, host: host)
        #expect(feed.showsInYourTurn(work, decisions: [decision]))
        decision.askerAgentID = hosted.id
        #expect(feed.showsInYourTurn(work, decisions: [decision]), "the question itself is not in Your turn")
        feed.take(try turn([decision.id: "needs_you"]), asked: t.addingTimeInterval(1))
        #expect(!feed.showsInYourTurn(work, decisions: [decision]))
        decision.isFYI = true
        #expect(feed.showsInYourTurn(work, decisions: [decision]))
        decision.isFYI = false
        // What tendd opened itself about the agent is not its question.
        decision.isSystemAsk = true
        #expect(feed.showsInYourTurn(work, decisions: [decision]))
    }

    /// The first read is on its way, or the last one failed, when the unit asks.
    @Test func aUnitThatAsksWhileNoAnswerIsInStaysListed() throws {
        let t = Date(timeIntervalSince1970: 1_800_000_000)
        let feed = FleetDecisionFeed()
        feed.noteUnits([unit(.running)], at: t.addingTimeInterval(-1))
        let read = feed.beginTurnRead()
        feed.noteUnits([unit(.needsYou)], at: t)
        feed.ingestTurn(try turn([:]), asked: t.addingTimeInterval(-0.5), read: read)
        #expect(feed.showsInYourTurn(unit(.needsYou), decisions: []))

        let (failed, work) = try asked(at: t)
        failed.take(nil, asked: t.addingTimeInterval(1))
        failed.take(try turn([:]), asked: t.addingTimeInterval(2))
        #expect(failed.showsInYourTurn(work, decisions: []))
    }

    @Test func anEarlierReadAnsweredLateChangesNothing() throws {
        let t = Date(timeIntervalSince1970: 1_800_000_000)
        let (feed, work) = try asked(at: t)
        let early = feed.beginTurnRead()
        feed.take(try turn([id: "deferred"]), asked: t.addingTimeInterval(2))
        feed.ingestTurn(try turn([id: "needs_you"]), asked: t.addingTimeInterval(1), read: early)
        #expect(!feed.showsInYourTurn(work, decisions: []))
        feed.ingestTurn(nil, asked: t.addingTimeInterval(1), read: early)
        #expect(feed.turn != nil)
    }

    @Test func theNumberCountsWhatTenddHasNotFiledYet() throws {
        let t = Date(timeIntervalSince1970: 1_800_000_000)
        let (feed, work) = try asked(at: t)
        #expect(feed.unreadCount([work], decisions: []) == 1)
        feed.take(try turn([id: "needs_you"]), asked: t.addingTimeInterval(1))
        #expect(feed.unreadCount([work], decisions: []) == 0, "now tendd's own count has it")
    }

    /// The board tells its feed of each change, also while it is hidden.
    @Test func theBoardTellsItsFeed() throws {
        let board = FleetHomeBoard()
        board.setWorks([unit(.running)])
        board.decisionFeed.take(try turn([:]), asked: .now)
        board.setWorks([unit(.needsYou)])
        #expect(board.decisionFeed.isUnread(id))
    }
}
