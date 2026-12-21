import Foundation
import Testing
@testable import Tend

private let local = TendFleetHostIdentity(alias: "mac", local: true, state: "online", mode: "local")
private let remote = TendFleetHostIdentity(alias: "mini", local: false, state: "online", mode: "control")

private let queueJSON = """
{"items":[
  {"kind":"human_request","request_id":"req_1","action":"decision","body":"Merge #12 now?",
   "decision":{"needed":"Merge #12 or hold for the perf run?","options":["Merge","Hold"],
     "recommendation":"Merge: the perf run is flaky and unrelated.",
     "evidence":[{"kind":"commit","sha":"1a2b3c4d","repo":"/src/tend"},
                 {"kind":"pull_request","url":"https://github.com/Open330/tend/pull/12"},
                 {"kind":"hologram","beam":1},
                 {"kind":"test","command":"cargo test","passed":true,"tail":"ok"}]},
   "from_session_id":"s-impl","from_pane":"%4","from_alias":"impl","work_id":"storage",
   "created_at":"2026-11-12T01:00:00.123456789Z"},
  {"kind":"agent_waiting","session_id":"s-2","agent_kind":"codex","pane":"%5","state":"waiting_input",
   "message":"Proceed?","since":"2026-11-12T01:01:00Z"},
  {"kind":"something_new","x":1},
  {"kind":"review","id":"rv_1","target":{"kind":"session","provider":"claude","session_id":"s-3"},
   "generation":1,"summary":"Check the retry path","anchor":"commit:abcdef12",
   "requested_at":"2026-11-12T01:02:00Z","requested_by":{"kind":"agent","label":"impl"},
   "decision":{"evidence":[{"kind":"diff","range":"main..feat/x"}]}}
],"truncated":false,"unavailable":["review items: locked"]}
"""

private func hello(_ capabilities: [String]) throws -> Data {
    try JSONSerialization.data(withJSONObject: [
        "ok": true, "min_protocol": 1, "max_protocol": 6,
        "capabilities": ["session_bytes_v1", "session_attachment_identity_v1", "work_control_v1"] + capabilities,
    ])
}

private final class Requests: @unchecked Sendable {
    private let lock = NSLock()
    private var objects: [[String: Any]] = []
    func add(_ object: [String: Any]) { lock.lock(); objects.append(object); lock.unlock() }
    var all: [[String: Any]] { lock.lock(); defer { lock.unlock() }; return objects }
}

private func message(host: TendFleetHostIdentity, id: String, created: String, status: String = "queued", session: String? = nil) throws -> TendOperatorMessage {
    let json = """
    {"id":"\(id)","kind":"question","body":"Which schema?","expects_reply":true,"work_mode":"read_only",
     "status":"\(status)","created_at":"\(created)",
     "decision":{"options":["v1","v2"]},
     "from":{"agent_kind":"codex","agent_session_id":"\(session ?? "s-\(id)")","pane":"%9","room":{"host":"tmux","window_id":"@1"},"alias":"db"},
     "to":{"agent_kind":"unknown","agent_session_id":"__tend_console__","pane":"console","room":{"host":"tmux","window_id":"@1"},"console":true}}
    """
    let request = try JSONDecoder().decode(TendCollaborationRequest.self, from: Data(json.utf8))
    return TendOperatorMessage(host: host, routePane: .operatorRoute, request: request)
}

@Suite struct DecisionQueueTests {
    @Test func decisionQueueDecodesEveryKindAndSkipsWhatItCannotRead() throws {
        let queue = try JSONDecoder().decode(TendPendingQueue.self, from: Data(queueJSON.utf8))
        #expect(queue.items.count == 3)
        #expect(queue.unavailable == ["review items: locked"])
        guard case .humanRequest(let human) = queue.items[0] else { Issue.record("not a human request"); return }
        #expect(human.decision?.options == ["Merge", "Hold"])
        // The unknown evidence kind is dropped; the others stay in order.
        #expect(human.decision?.evidence == [
            .commit(sha: "1a2b3c4d", repo: "/src/tend"),
            .pullRequest(url: "https://github.com/Open330/tend/pull/12"),
            .test(command: "cargo test", passed: true, tail: "ok"),
        ])
        guard case .review(let review) = queue.items[2] else { Issue.record("not a review"); return }
        // Typed evidence first, then the anchor read as evidence.
        #expect(review.allEvidence == [.diff(range: "main..feat/x", repo: nil), .commit(sha: "abcdef12", repo: nil)])
    }

    @Test func decisionQueueIsReadAsTheConsoleOnlyWhenTheDaemonHasIt() async throws {
        let requests = Requests()
        let client = TendIPCClient(socketPath: "/tmp/tend-decisions.sock") { _, payload in
            let object = try #require(JSONSerialization.jsonObject(with: payload) as? [String: Any])
            requests.add(object)
            if object["kind"] as? String == "hello" { return try hello(["decision_queue_v1", "review_items_v1"]) }
            let queue = try JSONSerialization.jsonObject(with: Data(queueJSON.utf8))
            return try JSONSerialization.data(withJSONObject: ["ok": true, "decision_queue": queue])
        }
        try await client.hello()
        let queue = try #require(try await client.decisionQueue())
        #expect(queue.items.count == 3)
        let sent = try #require(requests.all.last)
        #expect(sent["kind"] as? String == "decision_queue")
        #expect((sent["origin"] as? [String: Any])?["console"] as? Bool == true)

        let older = TendIPCClient(socketPath: "/tmp/tend-decisions-old.sock") { _, payload in
            let object = try #require(JSONSerialization.jsonObject(with: payload) as? [String: Any])
            #expect(object["kind"] as? String == "hello", "an older daemon is never asked for the queue")
            return try hello(["review_items_v1"])
        }
        try await older.hello()
        #expect(try await older.decisionQueue() == nil)
    }

    @Test func homeListsTheQueueThenOtherHostsQuestionsOnce() throws {
        let queue = try JSONDecoder().decode(TendPendingQueue.self, from: Data(queueJSON.utf8))
        let messages = [
            try message(host: local, id: "req_1", created: "2026-11-12T01:00:00Z"),
            try message(host: remote, id: "req_r", created: "2026-11-12T00:00:00Z"),
            try message(host: remote, id: "req_done", created: "2026-11-12T00:00:00Z", status: "completed"),
        ]
        let decisions = FleetDecisions.merge(queue: queue, reviews: [], messages: messages, localHost: local)
        // The waiting agent is already a Work card; the local request is the
        // queue's copy; the remote one follows; the answered one is gone.
        #expect(decisions.map(\.id) == ["human:mac:req_1", "review:rv_1", "human:mini:req_r"])
        #expect(decisions[0].detail == "Merge #12 now?", "the queue's copy wins")

        // A partial queue (its human-request source unavailable) is not
        // proof of absence: this Mac's mailbox copy still shows.
        let partial = TendPendingQueue(items: [], unavailable: ["human requests: locked"])
        let local2 = try message(host: local, id: "req_2", created: "2026-11-12T01:00:00Z")
        #expect(FleetDecisions.merge(queue: partial, reviews: [], messages: [local2], localHost: local).map(\.id) == ["human:mac:req_2"])
        // A complete queue that no longer holds it means it was answered;
        // the mailbox's older copy does not bring it back.
        #expect(FleetDecisions.merge(queue: TendPendingQueue(), reviews: [], messages: [local2], localHost: local).isEmpty)
        // An entry this app could not decode makes the read partial too.
        #expect(!queue.isComplete && queue.undecoded == 1)
        #expect(decisions[0].title == "Merge #12 or hold for the perf run?")
        #expect(decisions[0].detail == "Merge #12 now?")
        #expect(decisions[0].asker == "@impl")
        #expect(decisions[2].options == ["v1", "v2"])
        #expect(decisions[2].host.alias == "mini")

        // Without the queue: this Mac's reviews, then every host's questions.
        let review = try #require({ if case .review(let item) = queue.items[2] { item } else { nil } }())
        let fallback = FleetDecisions.merge(queue: nil, reviews: [review], messages: messages, localHost: local)
        #expect(fallback.map(\.id) == ["review:rv_1", "human:mini:req_r", "human:mac:req_1"])
    }

    @Test func tendsOwnItemsComeAfterAgentsQuestionsAndResults() throws {
        // This Mac's queue marks its own items; another host's older tendd
        // only names the service that opened them.
        let json = """
        {"items":[
          {"kind":"human_request","request_id":"req_sys","action":"choice","body":"Tend cannot verify…",
           "from_session_id":"tend:peer-recovery","from_pane":"tend-recovery","created_at":"2026-10-01T00:00:00Z","system":true},
          {"kind":"human_request","request_id":"req_q","action":"choice","body":"Merge?",
           "from_session_id":"s-q","from_pane":"%4","created_at":"2026-11-12T01:00:00Z"}
        ],"truncated":false}
        """
        let queue = try JSONDecoder().decode(TendPendingQueue.self, from: Data(json.utf8))
        let messages = [
            try message(host: remote, id: "req_muxa", created: "2026-10-01T00:00:00Z", session: "muxa:peer-recovery"),
            try message(host: remote, id: "req_r", created: "2026-11-12T00:00:00Z"),
        ]
        let decisions = FleetDecisions.merge(queue: queue, reviews: [], messages: messages, localHost: local)
        #expect(decisions.map(\.id) == ["human:mac:req_q", "human:mini:req_r", "human:mac:req_sys", "human:mini:req_muxa"])
        #expect(decisions.map(\.isSystemAsk) == [false, false, true, true])
    }

    @Test func evidenceOpensChangesOnlyForAReadableLocalCheckout() throws {
        let queue = try JSONDecoder().decode(TendPendingQueue.self, from: Data(queueJSON.utf8))
        var decisions = FleetDecisions.merge(queue: queue, reviews: [], messages: [], localHost: local)
        let human = decisions[0]
        #expect(FleetEvidenceAction.of(.commit(sha: "1a2b3c4d", repo: "/src/tend"), decision: human)
            == .changes(FleetRevisionTarget(repo: "/src/tend", revision: try #require(ChangesRevision(commit: "1a2b3c4d")))))
        #expect(FleetEvidenceAction.of(.pullRequest(url: "https://github.com/o/r/pull/1"), decision: human)
            == .url(try #require(URL(string: "https://github.com/o/r/pull/1"))))
        if case .unavailable = FleetEvidenceAction.of(.pullRequest(url: "file:///etc/passwd"), decision: human) {} else {
            Issue.record("only web addresses open in the browser")
        }
        // No checkout recorded: the asking agent's working directory, once known.
        var review = decisions[1]
        if case .unavailable = FleetEvidenceAction.of(.diff(range: "main..feat/x", repo: nil), decision: review) {} else {
            Issue.record("a range with no checkout cannot open")
        }
        review.askerCwd = "/src/tend-wt"
        #expect(FleetEvidenceAction.of(.diff(range: "main..feat/x", repo: nil), decision: review)
            == .changes(FleetRevisionTarget(repo: "/src/tend-wt", revision: try #require(ChangesRevision(range: "main..feat/x")))))
        // Anything that reads as a git option never reaches git.
        if case .unavailable = FleetEvidenceAction.of(.diff(range: "--output=/tmp/x", repo: "/src/tend"), decision: review) {} else {
            Issue.record("an option-like range must not open")
        }
        // Another host's checkout is not on this Mac's disk.
        decisions = FleetDecisions.merge(queue: nil, reviews: [], messages: [try message(host: remote, id: "r", created: "2026-11-12T00:00:00Z")], localHost: local)
        if case .unavailable = FleetEvidenceAction.of(.commit(sha: "1a2b3c4d", repo: "/src/tend"), decision: decisions[0]) {} else {
            Issue.record("a remote host's commit cannot open here")
        }
        #expect(TendEvidence.pullRequestLabel("https://github.com/Open330/tend/pull/12") == "Open330/tend#12")
    }

    @Test func askersAreFoundOnTheSameHostOnly() throws {
        let queue = try JSONDecoder().decode(TendPendingQueue.self, from: Data(queueJSON.utf8))
        let decisions = FleetDecisions.merge(queue: queue, reviews: [], messages: [], localHost: local)
        let agent = try JSONDecoder().decode(TendAgent.self, from: Data("""
        {"kind":"claude","agent_session_id":"s-impl","cwd":"/src/tend","state":"idle"}
        """.utf8))
        let attached = FleetDecisions.attachAskers(decisions, agents: [
            TendHostedAgent(host: remote, agent: agent, pane: nil),
            TendHostedAgent(host: local, agent: agent, pane: nil),
        ])
        #expect(attached[0].askerCwd == "/src/tend")
        #expect(attached[0].askerAgentID == "mac:\(agent.id)")
        #expect(attached[0].project == "tend")
    }

    @Test func aQuestionWhoseAskerItsHostDoesNotListIsFlaggedOnlyAfterAGrace() throws {
        let messages = [
            try message(host: remote, id: "req_live", created: "2026-11-12T00:00:00Z", session: "s-live"),
            try message(host: remote, id: "req_dead", created: "2026-11-12T00:00:01Z", session: "s-dead"),
            try message(host: remote, id: "req_pending", created: "2026-11-12T00:00:02Z", session: "pending-pane:default:%50"),
            try message(host: remote, id: "req_wake", created: "2026-11-12T00:00:03Z", session: "tend:reply-wake"),
            try message(host: local, id: "req_local", created: "2026-11-12T00:00:04Z", session: "s-dead"),
            // A new live asker whose question arrived before the board
            // snapshot that lists it.
            try message(host: remote, id: "req_new", created: "2026-11-12T01:00:00Z", session: "s-new"),
        ]
        let decisions = FleetDecisions.merge(queue: nil, reviews: [], messages: messages, localHost: local)
        let agent = try JSONDecoder().decode(TendAgent.self, from: Data("""
        {"kind":"codex","agent_session_id":"s-live","cwd":"/src/tend","state":"idle"}
        """.utf8))
        // Only `mini`'s agents are known: `mac` lists none (disconnected or
        // not loaded yet), so nothing there is flagged.
        let attached = FleetDecisions.attachAskers(decisions, agents: [TendHostedAgent(host: remote, agent: agent, pane: nil)])
        let now = try #require(TendUsageTimestamp.parse("2026-11-12T01:05:00Z"))
        let shown = Dictionary(uniqueKeysWithValues: attached.map { ($0.id, $0.asksUnlisted(at: now)) })
        #expect(shown["human:mini:req_live"] == false)
        #expect(shown["human:mini:req_dead"] == true)
        #expect(shown["human:mini:req_pending"] == false, "a pending address has no agent row yet")
        #expect(shown["human:mini:req_wake"] == false, "tendd's own items are not an agent's question")
        #expect(shown["human:mac:req_local"] == false)
        // Unlisted, but asked five minutes ago: the board may not have
        // caught up with a new agent yet, so nothing is said.
        let fresh = try #require(attached.first { $0.id == "human:mini:req_new" })
        #expect(fresh.askerUnlisted)
        #expect(!fresh.asksUnlisted(at: now))
        let asked = try #require(fresh.since)
        #expect(!fresh.asksUnlisted(at: asked.addingTimeInterval(FleetDecision.unlistedGrace - 1)))
        #expect(fresh.asksUnlisted(at: asked.addingTimeInterval(FleetDecision.unlistedGrace)))
        #expect(FleetDecisions.attachAskers(decisions, agents: []).allSatisfy { !$0.askerUnlisted })
    }

    @Test(.enabled(if: GitRunner.shared != nil))
    func recordedRevisionsResolveToTheirTwoEnds() async throws {
        let git = try #require(GitRunner.shared)
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("tend-revision-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let dir = root.path
        func run(_ args: String...) async -> String {
            let output = await git.run(
                ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"] + args,
                in: dir, limit: 1 << 20, timeout: 10
            )
            #expect(output.status == 0, "git \(args.joined(separator: " ")): \(output.stderr)")
            return output.stdoutText.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        _ = await run("init", "-q", "-b", "main")
        try "one\n".write(toFile: "\(dir)/a.txt", atomically: true, encoding: .utf8)
        _ = await run("add", ".")
        _ = await run("commit", "-q", "-m", "first")
        let first = await run("rev-parse", "HEAD")
        _ = await run("checkout", "-q", "-b", "feat")
        try "one\ntwo\n".write(toFile: "\(dir)/a.txt", atomically: true, encoding: .utf8)
        try "new\n".write(toFile: "\(dir)/b.txt", atomically: true, encoding: .utf8)
        _ = await run("add", ".")
        _ = await run("commit", "-q", "-m", "second")
        let second = await run("rev-parse", "HEAD")
        // A working-tree edit never shows in a recorded revision.
        try "dirty\n".write(toFile: "\(dir)/a.txt", atomically: true, encoding: .utf8)

        let loader = ChangesLoader(git: git)
        let commit = try await loader.resolve(try #require(ChangesRevision(commit: String(second.prefix(10)))), root: dir).get()
        #expect(commit.sha == first)
        #expect(commit.head == second)
        let files = try await loader.branchFiles(root: dir, base: commit).get()
        #expect(files.map { "\($0.path) +\($0.added ?? -1) -\($0.deleted ?? -1)" }.sorted() == ["a.txt +1 -0", "b.txt +1 -0"])
        let diff = try await loader.diff(root: dir, file: try #require(files.first { $0.path == "a.txt" }), base: commit).get()
        #expect(diff.file.hunks.flatMap(\.lines).contains { $0.kind == .added && $0.text == "two" })
        #expect(!diff.file.hunks.flatMap(\.lines).contains { $0.text == "dirty" })

        // The root commit compares with the empty tree.
        let rootCommit = try await loader.resolve(try #require(ChangesRevision(commit: first)), root: dir).get()
        #expect(rootCommit.head == first)
        #expect(try await loader.branchFiles(root: dir, base: rootCommit).get().map(\.path) == ["a.txt"])

        let range = try await loader.resolve(try #require(ChangesRevision(range: "main..feat")), root: dir).get()
        #expect(range.sha == first && range.head == second)
        let symmetric = try await loader.resolve(try #require(ChangesRevision(range: "main...feat")), root: dir).get()
        #expect(symmetric.sha == first && symmetric.head == second)
        if case .success = await loader.resolve(try #require(ChangesRevision(commit: "deadbeef")), root: dir) {
            Issue.record("an unknown commit must not resolve")
        }
        if case .success = await loader.resolve(try #require(ChangesRevision(range: "main")), root: dir) {
            Issue.record("one revision alone compares with the working tree and must not open")
        }
        #expect(ChangesRevision(range: "--output=x") == nil)
        #expect(ChangesRevision(commit: "xyz") == nil)
    }

    /// A partial clone's missing blobs stay missing: Changes never fetches
    /// from the promisor remote, whatever git version honours which switch.
    @Test(.enabled(if: GitRunner.shared != nil))
    func aPartialCloneIsNeverFetchedFrom() async throws {
        let git = try #require(GitRunner.shared)
        let base = FileManager.default.temporaryDirectory.appendingPathComponent("tend-promisor-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: base, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let source = base.appendingPathComponent("src").path
        let clone = base.appendingPathComponent("clone").path
        try FileManager.default.createDirectory(atPath: source, withIntermediateDirectories: true)
        // Plain git, outside the app's settings, to build the fixture.
        func plain(_ args: [String], in dir: String) async -> GitOutput {
            let output = await BoundedProcess.run(
                executable: git.executable,
                arguments: ["-C", dir, "-c", "user.name=t", "-c", "user.email=t@example.com",
                            "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"] + args,
                limit: 1 << 20, timeout: 20
            )
            #expect(output.status == 0, "git \(args.joined(separator: " ")): \(output.stderr)")
            return output
        }
        _ = await plain(["init", "-q", "-b", "main"], in: source)
        try "one\n".write(toFile: "\(source)/a.txt", atomically: true, encoding: .utf8)
        _ = await plain(["add", "."], in: source)
        _ = await plain(["commit", "-q", "-m", "first"], in: source)
        try "one\ntwo\n".write(toFile: "\(source)/a.txt", atomically: true, encoding: .utf8)
        _ = await plain(["commit", "-q", "-am", "second"], in: source)
        _ = await plain(["config", "uploadpack.allowfilter", "true"], in: source)
        _ = await plain(["clone", "-q", "--no-checkout", "--filter=blob:none", "file://\(source)", clone], in: base.path)
        let head = await plain(["rev-parse", "HEAD"], in: clone).stdoutText.trimmingCharacters(in: .whitespacesAndNewlines)
        func missing() async -> Int {
            let output = await plain(["rev-list", "--objects", "--missing=print", "HEAD"], in: clone)
            return output.stdoutText.split(separator: "\n").filter { $0.hasPrefix("?") }.count
        }
        let before = await missing()
        #expect(before > 0, "the fixture must start with promised blobs")

        let loader = ChangesLoader(git: git)
        let revision = try #require(ChangesRevision(commit: head))
        let resolved = try await loader.resolve(revision, root: clone).get()
        let files = try await loader.branchFiles(root: clone, base: resolved).get()
        if let file = files.first {
            if case .success(let loaded) = await loader.diff(root: clone, file: file, base: resolved) {
                #expect(loaded.file.hunks.isEmpty, "a promised blob must not be fetched to show its diff")
            }
        }
        #expect(await missing() == before, "Changes fetched from the promisor remote")
    }

    @MainActor
    @Test func oneAnswerIsOpenAtATimeAndReopeningKeepsItsText() {
        let feed = FleetDecisionFeed()
        let first = feed.draft(for: "a")
        let second = feed.draft(for: "b")
        first.wrappedValue = "half an answer"
        second.wrappedValue = ""
        #expect(first.wrappedValue == nil, "only one composer is open")
        #expect(second.wrappedValue == "")
        first.wrappedValue = ""
        #expect(first.wrappedValue == "half an answer", "reopening keeps the text")
        #expect(second.wrappedValue == nil)
        first.wrappedValue = "Merge now"
        #expect(first.wrappedValue == "Merge now", "an option replaces it")
        first.wrappedValue = nil
        first.wrappedValue = ""
        #expect(first.wrappedValue == "", "Cancel discards it")
    }

    @MainActor
    @Test func declineStartsItsOwnComposerAndCancelForgetsIt() {
        let drafts = FleetDecisionDrafts()
        let row = drafts.row(for: "q")
        let answer = drafts.binding(for: "q")
        answer.wrappedValue = ""
        answer.wrappedValue = "half an answer"
        // Decline… on the same card: the answer is not a reason.
        row.update("", mode: .decline)
        #expect(row.mode == .decline)
        #expect(row.value == "")
        drafts.binding(for: "q").wrappedValue = "not now"
        #expect(row.mode == .decline, "typing keeps the purpose")
        #expect(row.value == "not now")
        // Another card's answer takes over; coming back keeps the reason.
        drafts.binding(for: "other").wrappedValue = ""
        #expect(row.value == nil)
        row.update("", mode: .decline)
        #expect(row.value == "not now")
        // Cancel closes it and the next one opens as an answer.
        row.update(nil)
        #expect(row.value == nil)
        #expect(row.mode == .answer)
    }

    @Test func aDeclineWithoutAReasonSendsTheStandardText() {
        #expect(FleetDecisions.declineBody("") == FleetDecisions.declinedBody)
        #expect(FleetDecisions.declineBody("  \n ") == FleetDecisions.declinedBody)
        #expect(FleetDecisions.declineBody(" Not this release ") == "Not this release")
        #expect(FleetDecisions.declinedBody.contains("declined"))
        #expect(!FleetDecisions.declinedBody.contains("dismissed"))
    }

    @MainActor
    @Test func aReviewOptionIsKeptApartFromTheNote() {
        let drafts = FleetDecisionDrafts()
        let row = drafts.row(for: "r")
        row.choose("Merge")
        #expect(row.option == "Merge")
        #expect(row.value == "", "the note starts empty, not as the option")
        drafts.binding(for: "r").wrappedValue = "ship it"
        #expect(row.option == "Merge", "typing a note keeps the option")
        // Another option starts a new note.
        drafts.binding(for: "other").wrappedValue = ""
        row.choose("Hold")
        #expect(row.option == "Hold")
        #expect(row.value == "")
        // Return… is not an Accept with an option.
        row.update("", mode: .decline)
        #expect(row.option == nil)
        row.choose("Merge")
        row.update(nil)
        #expect(row.option == nil, "Cancel forgets it")
    }

    @Test func anAcceptedOptionIsRecordedAsTenddWritesIt() {
        // crates/tend/src/review.rs decision_note: the option, then the note.
        #expect(FleetDecisions.decisionNote(option: "Merge", note: "") == "chose: Merge")
        #expect(FleetDecisions.decisionNote(option: "Merge", note: " after CI \n") == "chose: Merge\nafter CI")
        #expect(FleetDecisions.decisionNote(option: nil, note: "tests missing") == "tests missing")
        #expect(FleetDecisions.decisionNote(option: nil, note: "  ") == nil)
    }

    @Test func onlyAnAnswerNeedsText() {
        // A question's answer needs text; its reason to decline does not.
        #expect(!FleetDecisions.canSend(.answer, isQuestion: true, text: " "))
        #expect(FleetDecisions.canSend(.answer, isQuestion: true, text: "Merge"))
        #expect(FleetDecisions.canSend(.decline, isQuestion: true, text: ""))
        // Return and Accept go without a note, and send none.
        #expect(FleetDecisions.canSend(.decline, isQuestion: false, text: ""))
        #expect(FleetDecisions.canSend(.answer, isQuestion: false, text: ""))
        #expect(FleetDecisions.reviewNote("") == nil)
        #expect(FleetDecisions.reviewNote(" \n") == nil)
        #expect(FleetDecisions.reviewNote("tests missing") == "tests missing")
    }

    @Test func theMetaLineNamesTheAskerHostAndProjectEvenOnThisMac() throws {
        let entry = try JSONDecoder().decode(TendHumanRequestEntry.self, from: Data("""
        {"request_id":"req_m","body":"Ship it?","from_session_id":"s1","from_pane":"%3","from_alias":"impl",
         "created_at":"2026-11-16T01:00:00Z"}
        """.utf8))
        var decision = FleetDecision(humanRequest: entry, host: local)
        decision.askerCwd = "/src/tend"
        #expect(FleetDecisions.metaLine(decision) == "@impl · mac · tend")
    }

    @MainActor
    @Test func aRecordedRevisionTakesNoReviewCommentsOrViewedMarks() throws {
        let revision = try #require(ChangesRevision(commit: "abcdef12"))
        let model = ChangesModel(source: ChangesSource(hostAlias: "local", isLocal: true, path: "/tmp"), revision: revision)
        #expect(model.compare == .revision)
        model.setCompare(.uncommitted)
        #expect(model.compare == .revision)
        #expect(model.draftKey == nil)
    }

    @Test func tendsOwnChecksComeFirstAndAreNotRepeatedAsEvidence() throws {
        let json = """
        {"kind":"review","id":"rv_9","target":{"kind":"work","workspace":"tend","work":"ENG-2"},
         "generation":1,"summary":"Done","requested_at":"2026-11-12T01:02:00Z",
         "requested_by":{"kind":"agent","label":"impl"},
         "verification":{"passed":true,"ran_at":"2026-11-12T01:01:00Z","checks":[
           {"command":"cargo test -p tend","name":"unit","passed":true,"exit_code":0,"tail":"ok"},
           {"command":"node --test","passed":true,"exit_code":0,"tail":"","future":1}]},
         "decision":{"evidence":[
           {"kind":"test","command":"cargo test -p tend","passed":true,"verified":true},
           {"kind":"test","command":"make lint","passed":true}]}}
        """
        let item = try JSONDecoder().decode(TendReviewItem.self, from: Data(json.utf8))
        let verification = try #require(item.verification)
        #expect(verification.passed)
        #expect(verification.checks.map(\.label) == ["unit", "node --test"])
        #expect(verification.checks.allSatisfy { $0.ending == nil })
        let decision = FleetDecision(review: item, host: local)
        #expect(decision.verification == verification)
        // The agent's own test stays; tend's copy of its check does not.
        #expect(decision.evidence == [.test(command: "make lint", passed: true, tail: nil)])
    }

    @Test func anAgentsOwnClaimAboutTheSameCommandStays() throws {
        let json = """
        {"kind":"review","id":"rv_8","target":{"kind":"work","workspace":"tend","work":"ENG-2"},
         "generation":1,"summary":"Done","requested_by":{"kind":"agent","label":"impl"},
         "verification":{"passed":true,"checks":[{"command":"cargo test","passed":true,"tail":""}]},
         "decision":{"evidence":[
           {"kind":"test","command":"cargo test","passed":true,"verified":true},
           {"kind":"test","command":"cargo test","passed":false,"tail":"agent saw a failure"}]}}
        """
        let item = try JSONDecoder().decode(TendReviewItem.self, from: Data(json.utf8))
        #expect(item.allEvidence == [.test(command: "cargo test", passed: false, tail: "agent saw a failure")])
    }

    @Test func aMalformedVerificationLeavesTheItemVisible() throws {
        let json = """
        {"kind":"review","id":"rv_7","target":{"kind":"session","provider":"claude","session_id":"s"},
         "generation":1,"summary":"Done","requested_by":{"kind":"agent"},
         "verification":"future-or-malformed-record",
         "decision":{"evidence":[{"kind":"test","command":"x","passed":true,"verified":true}]}}
        """
        let item = try JSONDecoder().decode(TendReviewItem.self, from: Data(json.utf8))
        #expect(item.verification == nil)
        // Without checks to show, tend's copy stays in the evidence.
        #expect(item.allEvidence == [.test(command: "x", passed: true, tail: nil)])
    }

    @Test func aFailedCheckSaysHowItEnded() throws {
        let json = """
        {"passed":true,"checks":[{"command":"a","passed":false,"exit_code":2,"tail":"boom"},
                                 {"command":"b","passed":false,"timed_out":true,"tail":""},
                                 {"command":"c","passed":false,"tail":""},{"bogus":true}]}
        """
        let verification = try JSONDecoder().decode(TendVerification.self, from: Data(json.utf8))
        // A record that says it passed while a check failed reads as failed.
        #expect(!verification.passed)
        #expect(verification.checks.map(\.ending) == ["exit 2", "timed out", "killed"])
    }

    @Test func aReviewWithoutChecksShowsNone() throws {
        let queue = try JSONDecoder().decode(TendPendingQueue.self, from: Data(queueJSON.utf8))
        guard case .review(let review) = queue.items[2] else { Issue.record("not a review"); return }
        #expect(review.verification == nil)
        #expect(FleetDecision(review: review, host: local).verification == nil)
    }

    @Test func anotherHostsReviewItemsAreKeyedByThatHostAndDecidedOnTheDashboard() throws {
        let json = """
        {"items":[
          {"kind":"review","id":"rv_1","target":{"kind":"session","provider":"claude","session_id":"s"},
           "generation":1,"summary":"Check it","requested_by":{"kind":"agent","label":"impl"}},
          {"kind":"human_request","request_id":"req_9","body":"?","from_session_id":"s","from_pane":"%1",
           "created_at":"2026-11-12T01:00:00Z"}
        ]}
        """
        let queue = try JSONDecoder().decode(TendPendingQueue.self, from: Data(json.utf8))
        let decisions = FleetDecisions.remoteReviews([(remote, queue)])
        // Only the review item: that host's questions come from its mailbox.
        #expect(decisions.map(\.id) == ["review:mini:rv_1"])
        #expect(decisions[0].host == remote)
        #expect(decisions[0].decidedOnDashboard)
        // The same id here is another item, decided here.
        let here = FleetDecisions.remoteReviews([(local, queue)])
        #expect(here.map(\.id) == ["review:rv_1"])
        #expect(!here[0].decidedOnDashboard)
    }

    @Test func onlyAControlHostThatTakesDecisionsIsRead() throws {
        func host(_ mode: String, _ capabilities: [String]?, state: String = "online", local: Bool = false) throws -> TendFleetHost {
            var object: [String: Any] = ["alias": "h", "local": local, "mode": mode, "state": state]
            if let capabilities { object["capabilities"] = capabilities }
            return try JSONDecoder().decode(TendFleetHost.self, from: JSONSerialization.data(withJSONObject: object))
        }
        let both = ["fleet_decision_queue_v1", "fleet_review_dispose_v1"]
        #expect(FleetDecisions.decidesReviews(try host("control", both)))
        #expect(!FleetDecisions.decidesReviews(try host("observe", both)))
        #expect(!FleetDecisions.decidesReviews(try host("control", ["fleet_decision_queue_v1"])))
        #expect(!FleetDecisions.decidesReviews(try host("control", nil)))
        #expect(!FleetDecisions.decidesReviews(try host("control", both, state: "offline")))
        #expect(!FleetDecisions.decidesReviews(try host("control", both, local: true)))
    }

    @Test func theDashboardLinkNamesTheItemAndItsHost() throws {
        #expect(TendDashboardLink.origin("https://u:p@tend.example.com/needs?x=1")?.absoluteString == "https://tend.example.com")
        #expect(TendDashboardLink.origin("http://[::1]:7878")?.absoluteString == "http://[::1]:7878")
        #expect(TendDashboardLink.origin("javascript:alert(1)") == nil)
        #expect(TendDashboardLink.origin("file:///etc/passwd") == nil)
        #expect(TendDashboardLink.origin(nil) == nil)
        let origin = try #require(TendDashboardLink.origin("http://127.0.0.1:7878"))
        #expect(TendDashboardLink.item("rv 1&x", host: "my host", on: origin)?.absoluteString
            == "http://127.0.0.1:7878/needs#item=rv%201%26x&host=my%20host")
    }
}

// MARK: - FYI (C1-A)

private let fyiQueueJSON = """
{"items":[
  {"kind":"human_request","request_id":"rq_decide","action":"decision","body":"Ship it?","attention":"decide",
   "from_session_id":"s-a","from_pane":"%1","created_at":"2026-11-30T01:00:00Z"},
  {"kind":"human_request","request_id":"rq_old","action":"decision","body":"Which schema?",
   "from_session_id":"s-b","from_pane":"%2","created_at":"2026-11-30T01:01:00Z"},
  {"kind":"human_request","request_id":"rq_fyi","action":"information","body":"Deployed v2 to staging.","attention":"fyi",
   "from_session_id":"s-c","from_pane":"%3","from_alias":"deploy","created_at":"2026-11-30T01:02:00Z"},
  {"kind":"human_request","request_id":"rq_gone","action":"information","body":"Done.","attention":"fyi",
   "from_session_id":"s-d","from_pane":"%4","created_at":"2026-11-30T01:03:00Z",
   "unanswerable":{"cause":"pane_gone","episode":"ep_d","since":"2026-11-30T01:10:00Z"}}
],"truncated":false,"unavailable":[]}
"""

private func fyiMessage(host: TendFleetHostIdentity, id: String, fyi: Bool) throws -> TendOperatorMessage {
    let json = """
    {"id":"\(id)","kind":"question","body":"FYI: merged","expects_reply":true,"work_mode":"read_only",
     "status":"queued","created_at":"2026-11-30T02:00:00Z","human_action":"information"\(fyi ? ",\"fyi\":true" : ""),
     "from":{"agent_kind":"codex","agent_session_id":"s-\(id)","pane":"%9","room":{"host":"tmux","window_id":"@1"},"alias":"db"},
     "to":{"agent_kind":"unknown","agent_session_id":"__tend_console__","pane":"console","room":{"host":"tmux","window_id":"@1"},"console":true}}
    """
    let request = try JSONDecoder().decode(TendCollaborationRequest.self, from: Data(json.utf8))
    return TendOperatorMessage(host: host, routePane: .operatorRoute, request: request)
}

@Suite struct FYITests {
    /// `attention` absent (an older tendd) or `decide` is a decision; only
    /// `fyi` is an FYI, and a folded question stays folded.
    @Test func anFYIIsListedApartAndNeverCountedAsYourTurn() throws {
        let queue = try JSONDecoder().decode(TendPendingQueue.self, from: Data(fyiQueueJSON.utf8))
        let attention = queue.items.compactMap { item -> TendRequestAttention?? in
            if case .humanRequest(let entry) = item { return .some(entry.attention) }
            return nil
        }
        #expect(attention == [.decide, nil, .fyi, .fyi])
        let decisions = FleetDecisions.merge(queue: queue, reviews: [], messages: [], localHost: local)
        #expect(decisions.filter(\.isFYI).map(\.id) == ["human:mac:rq_fyi"])
        #expect(decisions.filter(\.isYourTurn).map(\.id) == ["human:mac:rq_decide", "human:mac:rq_old"])
        #expect(FleetFYI.items(decisions).map(\.id) == ["human:mac:rq_fyi"])

        let counts = FleetBoard.counts(works: [], decisions: decisions, marks: FleetReviewMarks())
        #expect(counts.yourTurn == 2, "the FYI and the folded question are not your turn")
        #expect(counts.fyi == 1)
        #expect(counts.count(.needsYou) == 2)
    }

    /// The mailbox's copy (another host's, or this Mac's from an older
    /// queue read) carries the declared flag too; the Dock and menu bar
    /// never count it, and nothing alerts for it.
    @Test func aMailboxFYIIsNotOnAnyBadge() throws {
        let fyi = try fyiMessage(host: remote, id: "rq_r", fyi: true)
        let decide = try fyiMessage(host: remote, id: "rq_q", fyi: false)
        #expect(fyi.request.isFYI && !decide.request.isFYI)
        #expect(FleetDecision(humanRequest: fyi).isFYI)
        #expect(!FleetDecision(humanRequest: decide).isFYI)
        let merged = FleetDecisions.merge(queue: TendPendingQueue(), reviews: [], messages: [fyi, decide], localHost: local)
        #expect(FleetBoard.counts(works: [], decisions: merged, marks: FleetReviewMarks()).yourTurn == 1)
        let summary = TendAttentionSummary.make(agents: [], messages: [fyi, decide], unread: [], paneKey: { $0.id })
        #expect(summary.decisions == 1)
        #expect(summary.dock == 1)
        #expect(summary.needsYouLine == "1 decision")
    }

    /// The operator Inbox lists an FYI labelled FYI, never under Needs
    /// Action, Need you or Waiting, and offers no answer box for it.
    @Test func theInboxNeverListsAnFYIAsNeedingYou() throws {
        let fyi = try fyiMessage(host: remote, id: "rq_r", fyi: true)
        let decide = try fyiMessage(host: remote, id: "rq_q", fyi: false)
        #expect(fyi.request.isOpenFYI && !fyi.request.asksPersonToDecide)
        #expect(!fyi.needsHumanDecision && !fyi.needsReply && !fyi.isAwaitingAgentReply)
        #expect(decide.request.asksPersonToDecide && decide.needsHumanDecision && decide.needsReply)
    }

    /// Seen goes to this Mac's tendd as `decision_seen`, to another host
    /// as `decision_seen_on_host`, both as the console from the Mac; a
    /// refusal is tendd's words; a daemon without the capability is never
    /// asked.
    @Test func seenSendsTheContractBodyAndShowsARefusal() async throws {
        let requests = Requests()
        let client = TendIPCClient(socketPath: "/tmp/tend-fyi.sock") { _, payload in
            let object = try #require(JSONSerialization.jsonObject(with: payload) as? [String: Any])
            requests.add(object)
            switch object["kind"] as? String {
            case "hello":
                return try hello(["decision_queue_v1", "collaboration_fyi_v1"])
            case "decision_seen":
                if object["request_id"] as? String == "rq_decide" {
                    return try JSONSerialization.data(withJSONObject: [
                        "ok": false, "error": "request rq_decide is a decision, not an FYI: answer it instead",
                    ])
                }
                return try JSONSerialization.data(withJSONObject: ["ok": true, "decision_seen": [
                    "request_id": "rq_fyi", "seen": ["at": "2026-11-30T03:00:00Z", "surface": "mac"],
                ]])
            case "decision_seen_on_host":
                return try JSONSerialization.data(withJSONObject: ["ok": false, "error": "mini is in observe mode"])
            default:
                return try JSONSerialization.data(withJSONObject: ["ok": true])
            }
        }
        try await client.hello()
        let outcome = try #require(try await client.decisionSeen(requestID: "rq_fyi"))
        #expect(outcome.requestID == "rq_fyi" && outcome.seen.surface == "mac" && !outcome.replay)
        let local = try #require(requests.all.last)
        #expect(local["kind"] as? String == "decision_seen")
        #expect(local["request_id"] as? String == "rq_fyi")
        #expect(local["by_label"] as? String == "mac")
        #expect(local["host"] == nil)
        let origin = try #require(local["origin"] as? [String: Any])
        #expect(origin["console"] as? Bool == true && origin["pane"] as? String == "")

        let refused = await #expect(throws: (any Error).self) { try await client.decisionSeen(requestID: "rq_decide") }
        #expect(refused?.localizedDescription.contains("is a decision, not an FYI") == true)

        let remoteRefused = await #expect(throws: (any Error).self) {
            try await client.decisionSeenOnHost(host: "mini", requestID: "rq_r")
        }
        #expect(remoteRefused?.localizedDescription.contains("mini is in observe mode") == true)
        let onHost = try #require(requests.all.last)
        #expect(onHost["kind"] as? String == "decision_seen_on_host")
        #expect(onHost["host"] as? String == "mini" && onHost["request_id"] as? String == "rq_r")
        #expect(onHost["by_label"] as? String == "mac")
        #expect((onHost["origin"] as? [String: Any])?["console"] as? Bool == true)

        let older = TendIPCClient(socketPath: "/tmp/tend-fyi-old.sock") { _, payload in
            let object = try #require(JSONSerialization.jsonObject(with: payload) as? [String: Any])
            #expect(object["kind"] as? String == "hello", "an older daemon is never sent Seen")
            return try hello(["decision_queue_v1"])
        }
        try await older.hello()
        await #expect(throws: (any Error).self) { try await older.decisionSeen(requestID: "rq_fyi") }
        await #expect(throws: (any Error).self) { try await older.decisionSeenOnHost(host: "mini", requestID: "rq_r") }
    }

    /// A seen FYI shows in history as Seen, not as the words Seen replied.
    @Test func aSeenFYIIsSeenInHistory() throws {
        let json = """
        {"items":[
          {"kind":"human_answer","request_id":"rq_fyi","body":"Deployed v2.","attention":"fyi",
           "from_session_id":"s","from_pane":"%3","from_alias":"deploy","created_at":"2026-11-30T01:00:00Z",
           "status":"completed","answer":"Seen by the person. This FYI needed no answer.",
           "answered_at":"2026-11-30T03:00:00Z",
           "seen":{"at":"2026-11-30T03:00:00Z","surface":"ios","by":"phone"}},
          {"kind":"human_answer","request_id":"rq_q","body":"Ship?","from_session_id":"s","from_pane":"%1",
           "created_at":"2026-11-30T01:00:00Z","status":"completed","answer":"Yes","answered_at":"2026-11-30T02:00:00Z"}
        ]}
        """
        let history = try JSONDecoder().decode(TendDecisionHistory.self, from: Data(json.utf8))
        #expect(history.undecoded == 0)
        guard case .humanAnswer(let answer) = history.items[0] else { Issue.record("not an answer"); return }
        #expect(answer.seen == TendSeenMark(at: "2026-11-30T03:00:00Z", surface: "ios", by: "phone"))
        #expect(answer.request.isFYI)
        let rows = history.items.map(FleetDecidedRow.init)
        #expect(rows.map(\.verdict) == [.seen, .answered])
        #expect(rows[0].label == "Seen")
        #expect(rows[0].said == nil, "not the reply Seen sent")
        #expect(rows[1].said == "Yes")
    }

    /// A decision the owner's paired device recorded says who, as its host
    /// verified (`verified_by`); a stamp that names nobody, or none, shows
    /// nothing and never hides the entry.
    @Test func aVerifiedOwnerDecisionNamesTheDeviceAndHub() throws {
        let json = """
        {"items":[
          {"kind":"human_answer","request_id":"rq_v","body":"Deploy?","action":"approval","from_session_id":"s",
           "from_pane":"%1","created_at":"2026-12-21T01:00:00Z","status":"completed","answer":"Approved.",
           "answered_at":"2026-12-21T02:00:00Z",
           "verified_by":{"device":"app:Muse#1a2b3c4d","hub":"jiun-mini","hub_node_id":"6f1c0e9a-0000-4000-8000-000000000001"}},
          {"kind":"human_answer","request_id":"rq_e","body":"Ship?","from_session_id":"s","from_pane":"%1",
           "created_at":"2026-12-21T01:00:00Z","status":"completed","answer":"Yes","answered_at":"2026-12-21T02:00:00Z",
           "verified_by":{"device":"","hub":"jiun-mini"}},
          {"kind":"human_answer","request_id":"rq_p","body":"Ship?","from_session_id":"s","from_pane":"%1",
           "created_at":"2026-12-21T01:00:00Z","status":"completed","answer":"Yes","answered_at":"2026-12-21T02:00:00Z"}
        ]}
        """
        let history = try JSONDecoder().decode(TendDecisionHistory.self, from: Data(json.utf8))
        #expect(history.undecoded == 0)
        guard case .humanAnswer(let answer) = history.items[0] else { Issue.record("not an answer"); return }
        #expect(answer.verifiedBy == TendVerifiedSender(device: "app:Muse#1a2b3c4d", hub: "jiun-mini", hubNodeID: "6f1c0e9a-0000-4000-8000-000000000001"))
        let rows = history.items.map(FleetDecidedRow.init)
        #expect(rows[0].verifiedBy?.text == "Verified: owner via app:Muse#1a2b3c4d (hub jiun-mini)")
        #expect(rows[1].verifiedBy == nil, "a stamp naming no device shows nothing")
        #expect(rows[2].verifiedBy == nil)
    }
}

/// A "did not start" item's answers operate its own host (`start_failed_card_v1`):
/// decided on this Mac when the host is this one, a handoff for another host's.
@Test func aStartThatDidNotStartIsDecidedOnItsOwnHost() throws {
    let json = """
    {"items":[{"kind":"human_request","request_id":"req_s","body":"The task did not start",
      "decision":{"options":["Retry","Edit draft","Discard"]},
      "from_session_id":"tend:start-failed","from_pane":"tend-start","from_alias":"Tend start",
      "created_at":"2026-12-01T01:00:00Z"}]}
    """
    let queue = try JSONDecoder().decode(TendPendingQueue.self, from: Data(json.utf8))
    guard case .humanRequest(let entry) = try #require(queue.items.first) else {
        Issue.record("expected a question")
        return
    }
    let here = FleetDecision(humanRequest: entry, host: local)
    #expect(!here.observeOnly)
    #expect(here.options == ["Retry", "Edit draft", "Discard"])
    let there = FleetDecision(humanRequest: entry, host: remote)
    #expect(there.observeOnly, "another host's start item is decided there")
    #expect(there.decidedElsewhere)
}
