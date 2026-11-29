import Foundation
import Testing
@testable import Tend

private let mac = TendFleetHostIdentity(alias: "mac", local: true, state: "online", mode: "local")
private let mini = TendFleetHostIdentity(alias: "mini", local: false, state: "online", mode: "control")

private func question(
    _ id: String,
    host: TendFleetHostIdentity = mac,
    workID: String? = nil,
    workspace: String? = nil,
    asker: String? = nil,
    evidence: [[String: Any]] = []
) throws -> FleetDecision {
    var object: [String: Any] = [
        "request_id": id, "body": "Which way?", "from_session_id": "s-\(id)", "from_pane": "%1",
        "created_at": "2026-11-29T01:00:00Z",
    ]
    if let workID { object["work_id"] = workID }
    if let workspace { object["workspace_id"] = workspace }
    if !evidence.isEmpty { object["decision"] = ["evidence": evidence] }
    let entry = try JSONDecoder().decode(TendHumanRequestEntry.self, from: JSONSerialization.data(withJSONObject: object))
    var decision = FleetDecision(humanRequest: entry, host: host)
    decision.askerAgentID = asker
    return decision
}

@Suite struct TaskResultTests {
    @Test func aTaskOwnsItsAgentsDecisionsAndItsWorkIDOnItsHosts() throws {
        let byAgent = try question("a", asker: "mac:agent-1")
        let byWork = try question("w", workID: "TASK-FIX-1A2B3C4D", workspace: "tend")
        let sameIDElsewhere = try question("x", host: mini, workID: "TASK-FIX-1A2B3C4D", workspace: "tend")
        let otherWork = try question("o", workID: "TASK-OTHER-00000000")
        let unrelated = try question("u", asker: "mac:agent-9")
        let mine = TaskResult.decisions(
            in: [byAgent, byWork, sameIDElsewhere, otherWork, unrelated],
            agentIDs: ["mac:agent-1"],
            work: TendWorkIdentity(workspaceID: "tend", workID: "TASK-FIX-1A2B3C4D"),
            hostAliases: ["mac"]
        )
        #expect(mine.map(\.id) == [byAgent.id, byWork.id])
    }

    @Test func aWorkBindingWinsOverTheAskerAndItsWorkspaceMustMatch() throws {
        let otherWorkspace = try question("ws", workID: "build", workspace: "other", asker: "mac:agent-1")
        let otherWorkByMyAgent = try question("ow", workID: "deploy", asker: "mac:agent-1")
        let mine = try question("m", workID: "build", workspace: "tend")
        let identity = TendWorkIdentity(workspaceID: "tend", workID: "build")
        let found = TaskResult.decisions(
            in: [otherWorkspace, otherWorkByMyAgent, mine],
            agentIDs: ["mac:agent-1"], work: identity, hostAliases: ["mac"]
        )
        #expect(found.map(\.id) == [mine.id])
        // Its last agent gone, the Work still finds what it recorded here,
        // and nothing another host recorded under the same name.
        let elsewhere = try question("e", host: mini, workID: "build", workspace: "tend")
        let orphaned = TaskResult.decisions(in: [mine, elsewhere], agentIDs: [], work: identity, hostAliases: [])
        #expect(orphaned.map(\.id) == [mine.id])
    }

    @Test func aWorkIDWithoutItsWorkspaceNeedsTheTasksOwnAsker() throws {
        let legacyMine = try question("l1", workID: "build", asker: "mac:agent-1")
        let legacyOther = try question("l2", workID: "build", asker: "mac:agent-2")
        let legacyNoAsker = try question("l3", workID: "build")
        let found = TaskResult.decisions(
            in: [legacyMine, legacyOther, legacyNoAsker],
            agentIDs: ["mac:agent-1"], work: TendWorkIdentity(workspaceID: "A", workID: "build"), hostAliases: ["mac"]
        )
        #expect(found.map(\.id) == [legacyMine.id])
    }

    @Test func aTaskWithoutWorkMatchesByAgentOnly() throws {
        let recorded = try question("w", workID: "storage")
        let mine = TaskResult.decisions(in: [recorded], agentIDs: [], work: nil, hostAliases: ["mac"])
        #expect(mine.isEmpty)
    }

    @Test func questionsNobodyCanAnswerStayFolded() throws {
        var folded = try question("f", asker: "mac:agent-1")
        folded.unanswerable = TendUnanswerable(cause: .ended, episode: "e1", since: "2026-11-29T01:00:00Z")
        let mine = TaskResult.decisions(in: [folded], agentIDs: ["mac:agent-1"], work: nil, hostAliases: ["mac"])
        #expect(mine.isEmpty)
    }

    @Test func pullRequestsAreWebLinksListedOnceInOrder() throws {
        let first = try question("1", evidence: [
            ["kind": "pull_request", "url": "https://github.com/Open330/tend/pull/12"],
            ["kind": "commit", "sha": "1a2b3c4d"],
            ["kind": "pull_request", "url": "file:///etc/passwd"],
        ])
        let second = try question("2", evidence: [
            ["kind": "pull_request", "url": "https://github.com/open330/tend/pull/12"],
            ["kind": "pull_request", "url": "https://github.com/Open330/tend/pull/13"],
        ])
        #expect(TaskResult.pullRequests(in: [first, second]).map(\.absoluteString) == [
            "https://github.com/Open330/tend/pull/12",
            "https://github.com/Open330/tend/pull/13",
        ])
    }

    @Test func summaryCountsTheWholeTreeSinceTheStartSnapshot() async throws {
        guard let git = GitRunner.shared else { return }
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("tend-task-result-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let index = root.appendingPathComponent(".git/tend-test-index").path
        func run(_ args: [String], scratch: Bool = false) async throws -> String {
            let output = await git.run(args, in: root.path, limit: 64 * 1024, timeout: 10, scratch: scratch ? GitScratch(index: index) : nil)
            #expect(output.status == 0, "git \(args.joined(separator: " ")): \(output.failureReason)")
            return output.stdoutText.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]
        _ = try await run(["init", "-q", "-b", "main"])
        _ = try await run(identity + ["commit", "-q", "--allow-empty", "-m", "start"])
        // Untracked at start: part of the snapshot, so never counted as new.
        try "already here\n".write(to: root.appendingPathComponent("pre.txt"), atomically: true, encoding: .utf8)
        // The contract's start snapshot: the whole tree through a scratch index.
        _ = try await run(["read-tree", "HEAD"], scratch: true)
        _ = try await run(["add", "-A"], scratch: true)
        let tree = try await run(["write-tree"], scratch: true)
        let snapshot = try await run(identity + ["commit-tree", tree, "-p", "HEAD", "-m", "snapshot"])

        try "one\ntwo\n".write(to: root.appendingPathComponent("a.txt"), atomically: true, encoding: .utf8)
        _ = try await run(["add", "a.txt"])
        _ = try await run(identity + ["commit", "-q", "-m", "a"])
        try "new\n".write(to: root.appendingPathComponent("b.txt"), atomically: true, encoding: .utf8)
        try "staged\n".write(to: root.appendingPathComponent("c.txt"), atomically: true, encoding: .utf8)
        _ = try await run(["add", "c.txt"])
        // Tracked after the start, and matching .gitignore now.
        try "d.log\n".write(to: root.appendingPathComponent(".gitignore"), atomically: true, encoding: .utf8)
        try "kept\n".write(to: root.appendingPathComponent("d.log"), atomically: true, encoding: .utf8)
        _ = try await run(["add", "-f", "d.log"])
        // A name that would be pathspec magic, and a split index.
        try "magic\n".write(to: root.appendingPathComponent(":test"), atomically: true, encoding: .utf8)
        _ = try await run(["add", "--", "./:test"])
        _ = try await run(["config", "core.splitIndex", "true"])
        _ = try await run(["update-index", "--split-index"])
        let gitDirBefore = try FileManager.default.contentsOfDirectory(atPath: root.appendingPathComponent(".git").path).sorted()
        // Contents, not times: any git read of a split index (`status`
        // too) refreshes the shared part's mtime so it is not expired.
        func sharedIndexTimes() throws -> [String: Data] {
            let dir = root.appendingPathComponent(".git").path
            var contents: [String: Data] = [:]
            for name in try FileManager.default.contentsOfDirectory(atPath: dir) where name.hasPrefix("sharedindex") || name == "index" {
                contents[name] = FileManager.default.contents(atPath: (dir as NSString).appendingPathComponent(name))
            }
            return contents
        }
        let indexTimesBefore = try sharedIndexTimes()
        let stagedBefore = try await run(["diff", "--cached", "--name-only"])
        let objectsBefore = try await run(["count-objects", "-v"])

        let source = ChangesSource(hostAlias: "mac", isLocal: true, path: root.path)
        guard case .loaded(let summary) = await TaskChangesSummaryModel.read(source, start: TaskStart(snapshot: snapshot, branch: "main")) else {
            Issue.record("no summary")
            return
        }
        #expect(summary.sinceTaskStart)
        #expect(summary.branch == "main")
        #expect(summary.movedTo == nil)
        // a.txt, b.txt, c.txt, .gitignore, d.log, :test.
        #expect(summary.files == 6)
        #expect(summary.added == 7)
        #expect(summary.deleted == 0)
        // The person's own index is left as it was.
        #expect(try await run(["diff", "--cached", "--name-only"]) == stagedBefore)
        // Nothing was written into the repository's object store.
        #expect(try await run(["count-objects", "-v"]) == objectsBefore)
        #expect(try FileManager.default.contentsOfDirectory(atPath: root.appendingPathComponent(".git").path).sorted() == gitDirBefore)
        let indexTimesAfter = try sharedIndexTimes()
        #expect(indexTimesAfter == indexTimesBefore, "the real index and its shared part keep their contents")

        guard case .loaded(let moved) = await TaskChangesSummaryModel.read(source, start: TaskStart(snapshot: snapshot, branch: "feature")) else {
            Issue.record("no summary")
            return
        }
        #expect(moved.movedTo == "main")

        // No recorded start: since the branch base, HEAD being main itself.
        guard case .loaded(let plain) = await TaskChangesSummaryModel.read(source) else {
            Issue.record("no summary")
            return
        }
        #expect(!plain.sinceTaskStart)
        // c.txt, d.log, :test staged; pre.txt, b.txt and .gitignore untracked.
        #expect(plain.files == 6)
    }

    @Test func aSnapshotThatIsNotHereSaysSoInsteadOfAnotherCount() async throws {
        guard let git = GitRunner.shared else { return }
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("tend-task-missing-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        _ = await git.run(["init", "-q", "-b", "main"], in: root.path, limit: 4096, timeout: 10)
        let source = ChangesSource(hostAlias: "mac", isLocal: true, path: root.path)
        let start = TaskStart(snapshot: String(repeating: "b", count: 40), branch: "main")
        #expect(await TaskChangesSummaryModel.read(source, start: start)
            == .unavailable(.error("Couldn't compare this checkout with the task's start")))
    }

    @Test func aFileTrackedAtStartThenRemovedFromTheIndexAndIgnoredCountsAsDeleted() async throws {
        guard let git = GitRunner.shared else { return }
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("tend-task-inverse-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]
        func run(_ args: [String]) async -> String {
            let output = await git.run(args, in: root.path, limit: 64 * 1024, timeout: 10)
            #expect(output.status == 0, "git \(args.joined(separator: " ")): \(output.failureReason)")
            return output.stdoutText.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        _ = await run(["init", "-q", "-b", "main"])
        try "keep\n".write(to: root.appendingPathComponent("secret.env"), atomically: true, encoding: .utf8)
        _ = await run(["add", "secret.env"])
        _ = await run(identity + ["commit", "-q", "-m", "start"])
        // The start snapshot, staged as tend stages it: the real index, then add -A.
        let start = await run(["rev-parse", "HEAD"])
        // Since then: untracked from the index, ignored, still on disk.
        _ = await run(["rm", "-q", "--cached", "secret.env"])
        try "secret.env\n".write(to: root.appendingPathComponent(".gitignore"), atomically: true, encoding: .utf8)
        let source = ChangesSource(hostAlias: "mac", isLocal: true, path: root.path)
        guard case .loaded(let summary) = await TaskChangesSummaryModel.read(source, start: TaskStart(snapshot: start, branch: "main")) else {
            Issue.record("no summary")
            return
        }
        // .gitignore added, secret.env gone from the tree: as tend would
        // snapshot it now.
        #expect(summary.files == 2)
        #expect(summary.deleted == 1)
    }

    @Test func aSparseFileAbsentFromDiskIsNotDeletedUnderASplitIndex() async throws {
        guard let git = GitRunner.shared else { return }
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("tend-task-sparse-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]
        func run(_ args: [String]) async -> String {
            let output = await git.run(args, in: root.path, limit: 64 * 1024, timeout: 10)
            #expect(output.status == 0, "git \(args.joined(separator: " ")): \(output.failureReason)")
            return output.stdoutText.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        _ = await run(["init", "-q", "-b", "main"])
        try "kept\n".write(to: root.appendingPathComponent("kept"), atomically: true, encoding: .utf8)
        try "here\n".write(to: root.appendingPathComponent("here"), atomically: true, encoding: .utf8)
        _ = await run(["add", "kept", "here"])
        _ = await run(identity + ["commit", "-q", "-m", "start"])
        let start = await run(["rev-parse", "HEAD"])
        _ = await run(["config", "core.splitIndex", "true"])
        _ = await run(["update-index", "--split-index"])
        _ = await run(["update-index", "--skip-worktree", "kept"])
        try FileManager.default.removeItem(at: root.appendingPathComponent("kept"))
        let source = ChangesSource(hostAlias: "mac", isLocal: true, path: root.path)
        guard case .loaded(let summary) = await TaskChangesSummaryModel.read(source, start: TaskStart(snapshot: start, branch: "main")) else {
            Issue.record("no summary")
            return
        }
        #expect(summary.files == 0, "a skip-worktree file is not a deletion, as at task start")
    }

    @Test func aGoneFolderSaysSo() async {
        let source = ChangesSource(hostAlias: "mac", isLocal: true, path: "/nonexistent/tend-\(UUID().uuidString)")
        let start = TaskStart(snapshot: String(repeating: "a", count: 40), branch: nil)
        #expect(await TaskChangesSummaryModel.read(source, start: start) == .unavailable(.error("This folder no longer exists")))
    }

    @Test func aRemoteCheckoutIsNotRead() async {
        let source = ChangesSource(hostAlias: "mini", isLocal: false, path: "/src/tend")
        #expect(await TaskChangesSummaryModel.read(source) == .unavailable(.remote("mini")))
    }
}

@Suite struct TaskCheckoutRecordTests {
    @Test func aWorkRecordGivesTheTaskItsStartAndOlderWorkGivesNone() throws {
        let snapshot = String(repeating: "c", count: 40)
        let json = """
        {"ok":true,"work_record":{"identity":{"workspace_id":"tend","work_id":"TASK-FIX-1A2B3C4D"},
          "metadata":{"title":"fix","stage":"in_progress"},
          "plan":{"cwd":"/src/tend","checkout":{"mode":"checkout","selected":"/src/tend","path":"/src/tend",
            "branch":"main","base":"main","base_commit":"\(snapshot)","start_snapshot":"\(snapshot)"}}},
         "review_items":[]}
        """
        let response = try JSONDecoder().decode(TendIPCResponse.self, from: Data(json.utf8))
        let record = try #require(response.workRecord?.value)
        #expect(record.plan?.checkout?.start == TaskStart(snapshot: snapshot, path: "/src/tend", branch: "main"))

        let older = """
        {"identity":{"workspace_id":"tend","work_id":"old"},"metadata":{"stage":"auto"},"plan":{"cwd":"/src/tend","checkout":{"bogus":1}}}
        """
        let plain = try JSONDecoder().decode(TendWorkRecord.self, from: Data(older.utf8))
        #expect(plain.plan?.cwd == "/src/tend", "an unreadable checkout never hides the rest of the plan")
        #expect(plain.plan?.checkout == nil)
    }

    @Test func pullRequestsStayOnceTheirResultIsDecided() {
        let urls = TaskResult.pullRequests(in: [], recorded: [.pullRequest(url: "https://github.com/o/r/pull/7"), .commit(sha: "abcdef12", repo: nil)])
        #expect(urls.map(\.absoluteString) == ["https://github.com/o/r/pull/7"])
    }
}

@MainActor
@Suite struct TaskRecordModelTests {
    nonisolated private static func hello() throws -> Data {
        try JSONSerialization.data(withJSONObject: [
            "ok": true, "min_protocol": 1, "max_protocol": 6,
            "capabilities": ["session_bytes_v1", "session_attachment_identity_v1", "work_control_v1", "work_backlog_v1"],
        ])
    }

    private static func settle(_ condition: () -> Bool) async {
        for _ in 0..<200 where !condition() { try? await Task.sleep(nanoseconds: 5_000_000) }
    }

    @Test func aRecordWithoutItsReviewListKeepsTheLinksItHad() async throws {
        let reply = Lock(with: #"{"ok":true,"work_record":{"identity":{"workspace_id":"tend","work_id":"T"},"metadata":{"stage":"in_progress"}},"review_items":[{"id":"rv_1","target":{"kind":"work","workspace":"tend","work":"T"},"generation":1,"summary":"done","requested_by":{"kind":"agent"},"decision":{"evidence":[{"kind":"pull_request","url":"https://github.com/o/r/pull/9"}]}}]}"#)
        let client = TendIPCClient(socketPath: "/tmp/tend-record-test.sock") { _, payload in
            let object = try #require(JSONSerialization.jsonObject(with: payload) as? [String: Any])
            if object["kind"] as? String == "hello" { return try Self.hello() }
            return Data(reply.value.utf8)
        }
        try await client.hello()
        let record = TaskRecordModel()
        let identity = TendWorkIdentity(workspaceID: "tend", workID: "T")
        record.load(identity, client: client)
        await Self.settle { record.start != .pending }
        #expect(record.start == .none)
        #expect(TaskResult.pullRequests(in: [], recorded: record.evidence).count == 1)

        // tendd could not read its review store: no list, not an empty one.
        reply.value = #"{"ok":true,"work_record":{"identity":{"workspace_id":"tend","work_id":"T"},"metadata":{"stage":"done"}}}"#
        record.load(identity, client: client, again: true, holding: [.pullRequest(url: "https://github.com/o/r/pull/10")])
        try? await Task.sleep(nanoseconds: 100_000_000)
        #expect(TaskResult.pullRequests(in: [], recorded: record.evidence + record.held).map(\.absoluteString)
            == ["https://github.com/o/r/pull/9", "https://github.com/o/r/pull/10"], "known links and the held one stay")
    }

    @Test func aMalformedCheckoutIsUnreadableNotAbsent() async throws {
        let client = TendIPCClient(socketPath: "/tmp/tend-record-test2.sock") { _, payload in
            let object = try #require(JSONSerialization.jsonObject(with: payload) as? [String: Any])
            if object["kind"] as? String == "hello" { return try Self.hello() }
            return Data(#"{"ok":true,"work_record":{"identity":{"workspace_id":"tend","work_id":"T"},"metadata":{"stage":"in_progress"},"plan":{"checkout":{"mode":7}}},"review_items":[]}"#.utf8)
        }
        try await client.hello()
        let record = TaskRecordModel()
        record.load(TendWorkIdentity(workspaceID: "tend", workID: "T"), client: client)
        await Self.settle { record.start != .pending }
        if case .unreadable = record.start {} else { Issue.record("expected unreadable, got \(record.start)") }
    }
}

private final class Lock<Value: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var stored: Value
    init(with value: Value) { stored = value }
    var value: Value {
        get { lock.lock(); defer { lock.unlock() }; return stored }
        set { lock.lock(); stored = newValue; lock.unlock() }
    }
}
