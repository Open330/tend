import Foundation
import Testing
@testable import Tend_Chat

/// GET /api/device/fleet?chat_since=…: the chat history a snapshot alone
/// loses (an answer overwritten between two looks, a new helper's first
/// answer, questions one after another) comes back, once, in its room.
@Suite struct ChatWireTests {
    @Test func readsTheChatFieldsInEitherSpelling() throws {
        let agent = #"{"agent_session_id":"a","pane":"%1","state":"idle"}"#
        let snake = try JSONDecoder().decode(WireFleet.self, from: Data(#"{"hosts":[],"chat_cursor":"c-1","chat_gap":true,"chat_events":[{"seq":7,"host":"h","agent":\#(agent)}]}"#.utf8))
        #expect(snake.chatCursor == "c-1")
        #expect(snake.chatGap == true)
        #expect(snake.chatEvents?.map(\.seq) == [7])
        #expect(snake.chatEvents?.first?.host == "h")
        #expect(snake.chatEvents?.first?.agent.sessionID == "a")

        let camel = try JSONDecoder().decode(WireFleet.self, from: Data(#"{"hosts":[],"chatCursor":"c-2","chatGap":false,"chatEvents":[]}"#.utf8))
        #expect(camel.chatCursor == "c-2")
        #expect(camel.chatGap == false)
        #expect(camel.chatEvents?.isEmpty == true)

        let old = try JSONDecoder().decode(WireFleet.self, from: Data(#"{"hosts":[]}"#.utf8))
        #expect(old.chatCursor == nil && old.chatEvents == nil && old.chatGap == nil)
    }

    /// The cursor covers every event in the answer: a broken one must fail
    /// the answer (the cursor stays), never be skipped while it moves on.
    @Test(arguments: [
        #"{"hosts":[],"chat_cursor":"c","chat_gap":false,"chat_events":[{"seq":"bad","host":"h","agent":{"agent_session_id":"a","state":"idle"}}]}"#,
        #"{"hosts":[],"chat_cursor":"c","chat_gap":false,"chat_events":[{"host":"h","agent":{"agent_session_id":"a","state":"idle"}}]}"#,
        #"{"hosts":[],"chat_cursor":"c","chat_gap":false,"chat_events":[{"seq":1,"host":"","agent":{"agent_session_id":"a","state":"idle"}}]}"#,
        #"{"hosts":[],"chat_cursor":"c","chat_gap":false,"chat_events":[{"seq":1,"agent":{"agent_session_id":"a","state":"idle"}}]}"#,
        #"{"hosts":[],"chat_cursor":"c","chat_gap":false,"chat_events":[{"seq":1,"host":"h","agent":{"agent_session_id":"","state":"idle"}}]}"#,
        #"{"hosts":[],"chat_cursor":"c","chat_gap":false,"chat_events":[{"seq":1,"host":"h","agent":{"state":"idle"}}]}"#,
        #"{"hosts":[],"chat_cursor":"c","chat_gap":false,"chat_events":[{"seq":1,"host":"h","agent":{"agent_session_id":"a"}}]}"#,
        #"{"hosts":[],"chat_cursor":"c","chat_gap":false,"chat_events":[{"seq":1,"host":"h"}]}"#,
        #"{"hosts":[],"chat_cursor":"c","chat_gap":false,"chat_events":{}}"#,
        #"{"hosts":[],"chat_cursor":"c","chat_gap":false}"#,
        #"{"hosts":[],"chat_cursor":"c","chat_events":[]}"#,
        #"{"hosts":[],"chat_events":[],"chat_gap":false}"#,
        #"{"hosts":[],"chat_cursor":"","chat_events":[],"chat_gap":false}"#,
        #"{"hosts":[],"chat_cursor":7,"chat_events":[],"chat_gap":false}"#,
        #"{"hosts":[],"chat_cursor":"c","chat_events":[],"chat_gap":"no"}"#,
    ])
    func aBrokenHistoryFailsTheWholeAnswer(json: String) {
        #expect(throws: DecodingError.self) { try JSONDecoder().decode(WireFleet.self, from: Data(json.utf8)) }
    }

    @Test func readsTheQuestionBeingAsked() throws {
        func agent(_ awaiting: String) throws -> WireAgent {
            try JSONDecoder().decode(WireAgent.self, from: Data(#"{"agent_session_id":"a","state":"waiting_input","awaiting_reply":\#(awaiting)}"#.utf8))
        }
        let asking = try agent(#"{"question":"Merge now?","since":"2026-12-14T00:00:05Z"}"#)
        #expect(asking.awaitingReply)
        #expect(asking.awaitingQuestion == "Merge now?")
        #expect(asking.awaitingSince == Timestamp.parse("2026-12-14T00:00:05Z"))
        let bare = try agent("true")
        #expect(bare.awaitingReply && bare.awaitingQuestion == nil && bare.awaitingSince == nil)
        let none = try agent("null")
        #expect(!none.awaitingReply && none.awaitingQuestion == nil)
    }

    @Test func theCursorCannotAddToTheQuery() {
        #expect(ChatClient.queryValue("AbC-1_2.3~") == "AbC-1_2.3~")
        #expect(ChatClient.queryValue("a&chat_since=x") == "a%26chat_since%3Dx")
    }
}

@MainActor
@Suite struct ChatReplayTests {
    private func at(_ second: Int) -> String { String(format: "2026-12-14T00:00:%02dZ", second) }

    private func agent(_ id: String = "a", session: String = "w1", state: String, response: String? = nil, responseAt: String? = nil, question: String? = nil, questionSince: String? = nil) -> [String: Any] {
        var agent: [String: Any] = ["agent_session_id": id, "kind": "claude_code", "pane": "%\(id)", "state": state, "tmux_session": session,
                                    "state_entered_at": at(0), "last_activity_at": at(0), "ai_title": "Task \(id)"]
        if let response { agent["last_response"] = response }
        if let responseAt { agent["last_response_at"] = responseAt }
        if let question {
            agent["last_notification"] = question
            agent["awaiting_reply"] = ["question": question, "since": questionSince ?? at(0)]
        }
        return agent
    }

    private func fleet(_ agents: [[String: Any]], cursor: String? = nil, events: [(UInt64, [String: Any])] = [], gap: Bool? = nil) throws -> WireFleet {
        var json: [String: Any] = ["hosts": [["alias": "h", "state": "online", "remote": ["agents": agents]]]]
        // As the dashboard sends them: all three, or none (an older one).
        if let cursor {
            json["chat_cursor"] = cursor
            json["chat_events"] = events.map { ["seq": $0.0, "host": "h", "agent": $0.1] as [String: Any] }
            json["chat_gap"] = gap ?? false
        }
        return try JSONDecoder().decode(WireFleet.self, from: JSONSerialization.data(withJSONObject: json))
    }

    private func count(_ store: ChatStore, _ text: String) -> Int {
        store.messages.filter { $0.text == text }.count
    }

    /// A store past its first look, at cursor `c1`.
    private func started(archive: ChatArchive? = nil) throws -> ChatStore {
        let store = ChatStore(prefs: .ephemeral(), archive: archive)
        store.receive(try fleet([agent(state: "working")], cursor: "c1"), asked: ChatStore.chatStart)
        #expect(store.chatCursor == "c1")
        return store
    }

    @Test func anAnswerTheNextSnapshotOverwroteStillShows() throws {
        let store = try started()
        // Between two looks: answer A, a new prompt, answer B.
        let now = try fleet([agent(state: "idle", response: "Answer B.", responseAt: at(4))], cursor: "c2",
                            events: [(1, agent(state: "idle", response: "Answer A.", responseAt: at(2))),
                                     (2, agent(state: "idle", response: "Answer B.", responseAt: at(4)))])
        store.receive(now, asked: "c1")
        #expect(count(store, "Answer A.") == 1)
        #expect(count(store, "Answer B.") == 1, "the snapshot does not repeat what the history said")
        #expect(store.chatCursor == "c2")
        // Fetched again with nothing new: nothing more.
        store.receive(try fleet([agent(state: "idle", response: "Answer B.", responseAt: at(4))], cursor: "c2"), asked: "c2")
        #expect(count(store, "Answer B.") == 1)
    }

    @Test func historyDeliveredTwiceShowsOnce() throws {
        let store = try started()
        // The same events again (a cursor kept from before they went in):
        // no stamp, so they are told apart by seq.
        let events: [(UInt64, [String: Any])] = [(5, agent(state: "idle", response: "Done."))]
        store.receive(try fleet([agent(state: "idle", response: "Done.")], cursor: "c2", events: events + events), asked: "c1")
        store.receive(try fleet([agent(state: "idle", response: "Done.")], cursor: "c2", events: events), asked: "c1")
        #expect(count(store, "Done.") == 1)
        #expect(Set(store.messages.map(\.id)).count == store.messages.count)
    }

    @Test func aHelperThatCameAndWentKeepsItsFirstAnswerInItsRoom() throws {
        let store = try started()
        let gone = agent("b", session: "w2", state: "idle", response: "Built the image.", responseAt: at(3))
        var stopped = agent("c", session: "w3", state: "stopped", response: "Cleaned up.", responseAt: at(5))
        stopped["pane"] = nil
        store.receive(try fleet([agent(state: "working")], cursor: "c2", events: [(1, gone), (2, stopped)]), asked: "c1")
        let built = try #require(store.messages.first { $0.text == "Built the image." })
        #expect(store.room(of: built) == "h#w2")
        let cleaned = try #require(store.messages.first { $0.text == "Cleaned up." })
        #expect(store.room(of: cleaned) == "h#w3", "a stopped helper is out of the baseline, not out of its room")
        #expect(store.messages(inRoom: "h#w2").contains { $0.id == built.id })
        #expect(store.helper("h/b") == nil, "it left: only the snapshot says who is here")
    }

    @Test func questionsOneAfterAnotherEachShow() throws {
        let store = try started()
        let first = agent(state: "waiting_input", question: "Use Postgres?", questionSince: at(2))
        let second = agent(state: "waiting_input", question: "Run the migration now?", questionSince: at(4))
        store.receive(try fleet([second], cursor: "c2", events: [(1, first), (2, second)]), asked: "c1")
        #expect(store.messages.filter { $0.isQuestion && $0.text == "Use Postgres?" }.count == 1)
        #expect(store.messages.filter { $0.isQuestion && $0.text == "Run the migration now?" }.count == 1)
        store.receive(try fleet([second], cursor: "c3"), asked: "c2")
        #expect(store.messages.filter { $0.isQuestion }.count == 2)
    }

    @Test func aGapIsSaidAndTheNewCursorKept() throws {
        let store = try started()
        store.receive(try fleet([agent(state: "idle", response: "Later.", responseAt: at(9))], cursor: "e2-0", gap: true), asked: "c1")
        #expect(store.messages.contains { $0.id.hasPrefix("gap-") && $0.author == .tend && $0.inMain })
        #expect(store.mainMessages.contains { $0.id.hasPrefix("gap-") }, "shown in Tend's room")
        #expect(count(store, "Later.") == 1, "the snapshot still tells what it can")
        #expect(store.chatCursor == "e2-0")
    }

    @Test func aFirstCursorIsNoGapAndNoHistory() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        let events: [(UInt64, [String: Any])] = [(1, agent(state: "idle", response: "Not mine."))]
        store.receive(try fleet([agent(state: "working")], cursor: "c1", events: events, gap: true), asked: ChatStore.chatStart)
        #expect(!store.messages.contains { $0.id.hasPrefix("gap-") })
        #expect(count(store, "Not mine.") == 0)
    }

    @Test func aDashboardWithoutHistoryWorksAsBefore() throws {
        let store = try started()
        // Downgraded: no chat_cursor. Snapshot diff only; no cursor kept.
        store.receive(try fleet([agent(state: "idle", response: "Plain.", responseAt: at(3))]), asked: "c1")
        #expect(count(store, "Plain.") == 1)
        #expect(store.chatCursor == nil)
        #expect(!store.messages.contains { $0.id.hasPrefix("gap-") })
    }

    @Test func theCursorIsSavedWithTheMessagesStillArriving() async throws {
        let archive = ChatArchive(folder: FileManager.default.temporaryDirectory.appending(path: "tend-chat-replay-\(UUID().uuidString)"))
        defer { try? FileManager.default.removeItem(at: archive.folder) }
        let store = ChatStore(prefs: .ephemeral(), archive: archive)
        // The first look lets its messages in one by one.
        store.receive(try fleet([agent(state: "waiting_input", question: "Ship it?")], cursor: "c1"), asked: ChatStore.chatStart)
        #expect(!store.messages.contains { $0.text == "Ship it?" }, "still arriving")
        await store.saveNow()
        let saved = try #require(archive.load("demo"))
        #expect(saved.chatCursor == "c1")
        #expect(saved.messages.contains { $0.text == "Ship it?" }, "saved with the cursor that covers it")

        // News on top of the arrivals lets them in first, in order.
        store.receive(try fleet([agent(state: "idle", response: "Shipped.", responseAt: at(6))], cursor: "c2",
                                events: [(1, agent(state: "idle", response: "Shipped.", responseAt: at(6)))]), asked: "c1")
        let ask = try #require(store.messages.firstIndex { $0.text == "Ship it?" })
        let shipped = try #require(store.messages.firstIndex { $0.text == "Shipped." })
        #expect(ask < shipped)
        #expect(Set(store.messages.map(\.id)).count == store.messages.count)

        // Picked up again: the cursor comes back with the messages.
        await store.saveNow()
        let again = ChatStore(prefs: .ephemeral(), archive: archive)
        again.startDemo()
        #expect(again.chatCursor == "c2")
        #expect(again.messages.contains { $0.text == "Shipped." })
    }

    @Test func seqAfterARestartIsNotTakenForTheSameSeqBefore() async throws {
        let archive = ChatArchive(folder: FileManager.default.temporaryDirectory.appending(path: "tend-chat-replay-\(UUID().uuidString)"))
        defer { try? FileManager.default.removeItem(at: archive.folder) }
        let store = try started(archive: archive)
        // No stamps: the answers are keyed by seq.
        store.receive(try fleet([agent(state: "idle", response: "Done.")], cursor: "c2",
                                events: [(1, agent(state: "idle", response: "Done."))]), asked: "c1")
        #expect(store.chatEpoch == 0)
        store.receive(try fleet([agent(state: "working")], cursor: "c3"), asked: "c2")
        // The dashboard restarted: gap, and its seq starts over at 1.
        store.receive(try fleet([agent(state: "idle", response: "Done.")], cursor: "r1", events: [(1, agent(state: "idle", response: "Done."))], gap: true), asked: "c3")
        #expect(store.chatEpoch == 1)
        #expect(count(store, "Done.") == 2, "another turn with the same words and seq still shows")
        #expect(Set(store.messages.map(\.id)).count == store.messages.count)

        // Kept with the cursor: the same history again after a relaunch
        // is not shown twice.
        await store.saveNow()
        let again = ChatStore(prefs: .ephemeral(), archive: archive)
        again.startDemo()
        #expect(again.chatEpoch == 1)
        #expect(try #require(archive.load("demo")).chatEpoch == 1)
    }

    @Test func sameEpochHistoryDeliveredAgainStaysOnce() throws {
        let store = try started()
        store.receive(try fleet([agent(state: "working")], cursor: "c2", gap: true), asked: "c1")
        let events: [(UInt64, [String: Any])] = [(9, agent(state: "idle", response: "Once."))]
        store.receive(try fleet([agent(state: "idle", response: "Once.")], cursor: "c3", events: events), asked: "c2")
        store.receive(try fleet([agent(state: "idle", response: "Once.")], cursor: "c3", events: events), asked: "c2")
        #expect(count(store, "Once.") == 1)
    }

    @Test func onlySeqKeyedIDsGetTheEpoch() {
        #expect(ChatStore.epochID("re-h/a-abc-s12", seqs: [12], epoch: 2) == "re-h/a-abc-s12-e2")
        #expect(ChatStore.epochID("start-h/a-s3", seqs: [3], epoch: 1) == "start-h/a-s3-e1")
        #expect(ChatStore.epochID("re-h/a-abc-s12", seqs: [12], epoch: 0) == "re-h/a-abc-s12", "before any restart: the ids kept so far")
        #expect(ChatStore.epochID("re-h/a-abc-1765670400000", seqs: [12], epoch: 2) == "re-h/a-abc-1765670400000", "stamped: as a snapshot keys it")
        #expect(ChatStore.epochID("re-h/a-s-abc", seqs: [12], epoch: 2) == "re-h/a-s-abc")
        #expect(ChatStore.epochID("re-h/a-abc-s7", seqs: [12], epoch: 2) == "re-h/a-abc-s7", "not this batch's seq")
    }

    @Test func aFirstCursorUnderKeptMessagesStartsANewEpoch() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.receive(try fleet([agent(state: "working")]), asked: ChatStore.chatStart)
        #expect(store.chatEpoch == 0 && store.chatCursor == nil, "an older dashboard: no cursor")
        store.receive(try fleet([agent(state: "working")], cursor: "c1"), asked: ChatStore.chatStart)
        #expect(store.chatEpoch == 1 && store.chatCursor == "c1")
    }

    @Test func stampedHistoryAfterAGapDoesNotRepeatAKeptAnswer() throws {
        let store = try started()
        let answered = agent(state: "idle", response: "Kept.", responseAt: at(3))
        store.receive(try fleet([answered], cursor: "c2"), asked: "c1")
        #expect(count(store, "Kept.") == 1)
        // Restarted and keeps that turn: same stamp, the same message.
        store.receive(try fleet([answered], cursor: "r1", events: [(1, answered)], gap: true), asked: "c2")
        #expect(count(store, "Kept.") == 1)
    }

    @Test func onlyTheQuestionStillAskedIsNews() throws {
        let asking = Helper(host: "h", sessionID: "a", kind: "claude_code", title: "Task a", project: nil, state: .needsYou,
                            question: "Run the migration now?", lastPrompt: nil, lastResponse: "B.", lastResponseAt: nil,
                            since: nil, recap: nil, handle: "task-a", styledLook: nil)
        func ask(_ text: String, _ key: String) -> ChatMessage {
            ChatMessage(id: "ask-h/a-\(key)", author: .helper(asking.id), text: text, at: Date(), kind: .question(options: []), thread: asking.id)
        }
        func answer(_ text: String, _ key: String) -> ChatMessage {
            ChatMessage(id: "re-h/a-\(key)", author: .helper(asking.id), text: text, at: Date(), thread: asking.id)
        }
        let batch = [answer("A.", "1"), ask("Use Postgres?", "2"), answer("B.", "3"), ask("Run the migration now?", "4")]
        let news = ChatStore.current(batch, helpers: [asking.id: asking])
        #expect(news.map(\.id) == ["re-h/a-3", "ask-h/a-4"], "the newest answer and the question still asked")

        var working = asking
        working.state = .working
        working.question = nil
        #expect(ChatStore.current(batch, helpers: [asking.id: working]).map(\.id) == ["re-h/a-3"], "answered since: no question to tell")
        #expect(ChatStore.current([ask("Use Postgres?", "2")], helpers: [asking.id: asking]).isEmpty, "an earlier question is not the one asked now")
    }
}
