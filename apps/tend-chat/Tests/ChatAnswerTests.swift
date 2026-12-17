import Foundation
import Testing
@testable import Tend_Chat

/// Answers and questions from replayed chat events and from snapshots:
/// nothing a snapshot overwrote goes missing, nothing shows twice.
@Suite struct ChatAnswerTests {
    let now = Date(timeIntervalSince1970: 1_800_000_000)

    private func agentJSON(_ session: String, state: String, response: String? = nil, stamp: String? = nil, question: String? = nil, since: String? = nil, pane: String? = "%1") -> [String: Any] {
        var agent: [String: Any] = ["kind": "claude_code", "agent_session_id": session, "state": state, "last_prompt": "Do the thing"]
        if let pane { agent["pane"] = pane }
        if let response { agent["last_response"] = response }
        if let stamp { agent["last_response_at"] = stamp }
        if question != nil || since != nil {
            var awaiting: [String: Any] = [:]
            if let question { awaiting["question"] = question }
            if let since { awaiting["since"] = since }
            agent["awaiting_reply"] = awaiting
        }
        return agent
    }

    private func event(_ seq: UInt64, _ agent: [String: Any], host: String = "mini") throws -> WireChatEvent {
        let json: [String: Any] = ["seq": seq, "host": host, "agent": agent]
        return try JSONDecoder().decode(WireChatEvent.self, from: JSONSerialization.data(withJSONObject: json))
    }

    private func helpers(_ agents: [[String: Any]], previous: [String: Helper] = [:]) throws -> [Helper] {
        let json: [String: Any] = ["hosts": [["alias": "mini", "local": true, "state": "online", "remote": ["agents": agents]]]]
        let fleet = try JSONDecoder().decode(WireFleet.self, from: JSONSerialization.data(withJSONObject: json))
        return FleetFeed.helpers(fleet, previous: previous, now: now)
    }

    private func byID(_ helpers: [Helper]) -> [String: Helper] {
        Dictionary(uniqueKeysWithValues: helpers.map { ($0.id, $0) })
    }

    private func answers(_ messages: [ChatMessage]) -> [String] {
        messages.filter { $0.id.hasPrefix("re-") }.map(\.text)
    }

    @Test func anAnswerASnapshotOverwroteStillShows() throws {
        let previous = byID(try helpers([agentJSON("s", state: "idle", response: "A")]))
        let events = [
            try event(1, agentJSON("s", state: "idle", response: "B")),
            try event(2, agentJSON("s", state: "idle", response: "C")),
        ]
        let (messages, baseline) = FleetFeed.replay(events, previous: previous, now: now)
        #expect(answers(messages) == ["B", "C"])
        #expect(baseline["mini/s"]?.lastResponse == "C")
        #expect(baseline["mini/s"]?.handle == previous["mini/s"]?.handle)
        // The snapshot that follows shows C too: nothing again.
        let next = FleetFeed.messages(old: baseline, new: try helpers([agentJSON("s", state: "idle", response: "C")], previous: baseline), computers: [], first: false, now: now)
        #expect(next.isEmpty)
    }

    @Test func aNewHelperThatAlreadyFinishedShowsItsAnswer() throws {
        let new = try helpers([agentJSON("n", state: "idle", response: "All done.")])
        let messages = FleetFeed.messages(old: [:], new: new, computers: [], first: false, now: now)
        #expect(messages.contains { $0.line == .startingOn(title: new[0].title) })
        #expect(answers(messages) == ["All done."])
    }

    @Test func aReplayedNewHelperShowsStartAndFirstAnswer() throws {
        let (messages, baseline) = FleetFeed.replay([try event(3, agentJSON("n", state: "idle", response: "First answer"))], previous: [:], now: now)
        #expect(messages.first?.id == "start-mini/n-s3")
        #expect(answers(messages) == ["First answer"])
        #expect(baseline["mini/n"] != nil)
    }

    @Test func aStoppedHelperIsNotAddedToTheBaseline() throws {
        let (messages, baseline) = FleetFeed.replay([try event(1, agentJSON("z", state: "stopped", response: "Bye", pane: nil))], previous: [:], now: now)
        #expect(answers(messages) == ["Bye"])
        #expect(baseline.isEmpty)
    }

    @Test func aSecondQuestionWhileAskingIsAsked() throws {
        let old = byID(try helpers([agentJSON("q", state: "waiting", question: "Merge now?", since: "2027-01-15T08:00:00Z")]))
        let other = try helpers([agentJSON("q", state: "waiting", question: "Which branch?", since: "2027-01-15T08:01:00Z")], previous: old)
        let messages = FleetFeed.messages(old: old, new: other, computers: [], first: false, now: now)
        #expect(messages.filter(\.isQuestion).map(\.text) == ["Which branch?"])
    }

    @Test func theSameQuestionAskedAgainIsAnotherAsk() throws {
        let old = byID(try helpers([agentJSON("q", state: "waiting", question: "Allow?", since: "2027-01-15T08:00:00Z")]))
        let again = try helpers([agentJSON("q", state: "waiting", question: "Allow?", since: "2027-01-15T08:05:00Z")], previous: old)
        let messages = FleetFeed.messages(old: old, new: again, computers: [], first: false, now: now)
        let asks = messages.filter(\.isQuestion)
        #expect(asks.count == 1)
        let first = FleetFeed.messages(old: [:], new: Array(old.values), computers: [], first: true, now: now).filter(\.isQuestion)
        #expect(first.count == 1 && first[0].id != asks[0].id)
        // Unchanged: no ask.
        #expect(FleetFeed.messages(old: byID(again), new: again, computers: [], first: false, now: now).isEmpty)
    }

    @Test func replayedQuestionsInARowEachShow() throws {
        let events = [
            try event(1, agentJSON("q", state: "waiting", question: "Allow?", since: "2027-01-15T08:00:00Z")),
            try event(2, agentJSON("q", state: "waiting", question: "Allow?", since: "2027-01-15T08:02:00Z")),
            try event(3, agentJSON("q", state: "waiting", question: "Which one?", since: "2027-01-15T08:03:00Z")),
        ]
        let previous = byID(try helpers([agentJSON("q", state: "working")]))
        let (messages, baseline) = FleetFeed.replay(events, previous: previous, now: now)
        let asks = messages.filter(\.isQuestion)
        #expect(asks.map(\.text) == ["Allow?", "Allow?", "Which one?"])
        #expect(Set(asks.map(\.id)).count == 3)
        #expect(asks[0].at == Timestamp.parse("2027-01-15T08:00:00Z"))
        #expect(baseline["mini/q"]?.question == "Which one?")
    }

    @Test func theSameWordsInAnotherTurnAreAnotherMessage() throws {
        let previous = byID(try helpers([agentJSON("s", state: "idle", response: "Done.")]))
        let events = [
            try event(5, agentJSON("s", state: "idle", response: "Done.")),
            try event(6, agentJSON("s", state: "idle", response: "Done.")),
        ]
        let (messages, _) = FleetFeed.replay(events, previous: previous, now: now)
        let ids = messages.filter { $0.id.hasPrefix("re-") }.map(\.id)
        #expect(ids.count == 2 && Set(ids).count == 2)
        let kept = FleetFeed.messages(old: [:], new: Array(previous.values), computers: [], first: true, now: now)
        #expect(Set(ids).isDisjoint(with: kept.map(\.id)))
    }

    @Test func stampedTurnsComeFromTheStampNotTheEvent() throws {
        let stamp = "2027-01-15T08:00:00Z"
        let previous = byID(try helpers([agentJSON("s", state: "idle", response: "Done.", stamp: stamp)]))
        // An event with the answer already seen (a race at the cursor):
        // the stamp says it is not new.
        let (same, _) = FleetFeed.replay([try event(1, agentJSON("s", state: "idle", response: "Done.", stamp: stamp))], previous: previous, now: now)
        #expect(answers(same).isEmpty)
        let (later, _) = FleetFeed.replay([try event(2, agentJSON("s", state: "idle", response: "Done.", stamp: "2027-01-15T08:09:00Z"))], previous: previous, now: now)
        #expect(answers(later) == ["Done."])
    }

    @Test func aBackAndForthWithoutStampsKeepsEveryAnswer() throws {
        let previous = byID(try helpers([agentJSON("s", state: "idle", response: "A")]))
        let events = [
            try event(1, agentJSON("s", state: "idle", response: "B")),
            try event(2, agentJSON("s", state: "idle", response: "A")),
        ]
        let (messages, baseline) = FleetFeed.replay(events, previous: previous, now: now)
        #expect(answers(messages) == ["B", "A"])
        let firstA = FleetFeed.messages(old: [:], new: Array(previous.values), computers: [], first: true, now: now).filter { $0.id.hasPrefix("re-") }
        #expect(!messages.contains { $0.id == firstA.first?.id })
        #expect(baseline["mini/s"]?.lastResponse == "A")
    }

    @Test func anAnswerThatIsOnlyTheQuestionShowsOnce() throws {
        let previous = byID(try helpers([agentJSON("q", state: "working")]))
        let (only, _) = FleetFeed.replay([try event(1, agentJSON("q", state: "waiting", response: "Ship it?", question: "Ship it?"))], previous: previous, now: now)
        #expect(only.map(\.text) == ["Ship it?"])
        #expect(only[0].isQuestion)

        let (more, _) = FleetFeed.replay([try event(2, agentJSON("q", state: "waiting", response: "Moved storage.\n\nShip it?", question: "Ship it?"))], previous: previous, now: now)
        #expect(more.count == 2)
        #expect(more[0].id.hasPrefix("re-") && !more[0].inMain)
        #expect(more[1].isQuestion && more[1].text == "Ship it?")
    }

    @Test func theDashboardsQuestionWinsOverTheNotification() throws {
        var agent = agentJSON("q", state: "waiting", response: "Long answer.\n\nLast paragraph", question: "Pick one?")
        agent["last_notification"] = "Claude needs your permission"
        let helper = try helpers([agent])[0]
        #expect(helper.question == "Pick one?")
    }

    @Test func waitingForInputOrAChoiceAsksWithoutAwaitingReply() throws {
        for state in ["waiting_input", "waiting_choice"] {
            var agent = agentJSON("w", state: state, response: "Earlier.")
            agent["last_notification"] = "Pick a branch"
            agent["state_entered_at"] = "2027-01-15T08:00:00Z"
            let helper = try helpers([agent])[0]
            #expect(helper.state == .needsYou)
            #expect(helper.question == "Pick a branch")
            #expect(helper.questionSince == Timestamp.parse("2027-01-15T08:00:00Z"))
            // Asked again on entering the state again: another ask.
            var again = agent
            again["state_entered_at"] = "2027-01-15T08:04:00Z"
            let next = FleetFeed.messages(old: byID([helper]), new: try helpers([again], previous: byID([helper])), computers: [], first: false, now: now)
            #expect(next.map(\.text) == ["Pick a branch"] && next[0].isQuestion)
        }
    }

    @Test func aReplayedSameQuestionWithoutSinceIsAskedAgainWithoutTheOldAnswer() throws {
        let asking = agentJSON("q", state: "waiting", response: "Earlier answer.", question: "Allow?")
        let previous = byID(try helpers([asking]))
        let (messages, _) = FleetFeed.replay([try event(4, asking), try event(5, asking)], previous: previous, now: now)
        #expect(messages.map(\.text) == ["Allow?", "Allow?"])
        let allQuestions = messages.allSatisfy { $0.isQuestion }
        #expect(allQuestions)
        #expect(Set(messages.map(\.id)).count == 2)
    }

    @Test func replayedLinesKeepTheRoomTheEventSaw() throws {
        var agent = agentJSON("z", state: "stopped", response: "Bye", pane: nil)
        agent["tmux_session"] = "w1"
        let (messages, _) = FleetFeed.replay([try event(1, agent)], previous: [:], now: now)
        #expect(!messages.isEmpty)
        let allInRoom = messages.allSatisfy { $0.room == "mini#w1" }
        #expect(allInRoom)
    }

    @Test func aSnapshotBackAndForthWithoutStampsGivesTheLastAnswerItsOwnID() throws {
        let a = byID(try helpers([agentJSON("s", state: "idle", response: "A")]))
        let first = FleetFeed.messages(old: [:], new: Array(a.values), computers: [], first: true, now: now).filter { $0.id.hasPrefix("re-") }
        let b = try helpers([agentJSON("s", state: "idle", response: "B")], previous: a)
        let toB = FleetFeed.messages(old: a, new: b, computers: [], first: false, now: now.addingTimeInterval(1))
        let backToA = FleetFeed.messages(old: byID(b), new: try helpers([agentJSON("s", state: "idle", response: "A")], previous: byID(b)), computers: [], first: false, now: now.addingTimeInterval(2))
        #expect(answers(toB) == ["B"] && answers(backToA) == ["A"])
        #expect(first.count == 1 && backToA[0].id != first[0].id)
    }

    @Test func aQuestionLiftedOrWorkAgainAsksNothing() throws {
        let old = byID(try helpers([agentJSON("q", state: "waiting", response: "Ship it?", question: "Ship it?")]))
        let working = try helpers([agentJSON("q", state: "working", response: "Ship it?")], previous: old)
        let messages = FleetFeed.messages(old: old, new: working, computers: [], first: false, now: now)
        #expect(!messages.contains { $0.isQuestion || $0.id.hasPrefix("re-") })
    }
}

/// The store itself keeps an older dashboard's A, B, then A again: the
/// last A is not dropped as the first one's duplicate.
@MainActor
@Suite struct ChatAnswerStoreTests {
    private func fleet(_ response: String?) throws -> WireFleet {
        var agent: [String: Any] = ["kind": "claude_code", "agent_session_id": "s", "pane": "%1", "state": response == nil ? "working" : "idle", "last_prompt": "Do the thing"]
        if let response { agent["last_response"] = response }
        let json: [String: Any] = ["hosts": [["alias": "h", "state": "online", "remote": ["agents": [agent]]]]]
        return try JSONDecoder().decode(WireFleet.self, from: JSONSerialization.data(withJSONObject: json))
    }

    @Test func anOlderDashboardsBackAndForthKeepsEveryAnswer() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.receive(try fleet(nil), asked: nil, first: true)
        for response in ["A", "B", "A"] {
            store.receive(try fleet(response), asked: nil)
        }
        let answers = store.messages.filter { $0.id.hasPrefix("re-") }
        #expect(answers.map(\.text) == ["A", "B", "A"])
        #expect(Set(answers.map(\.id)).count == 3)
        // Looked at again unchanged: nothing more.
        store.receive(try fleet("A"), asked: nil)
        #expect(store.messages.filter { $0.id.hasPrefix("re-") }.count == 3)
    }
}
