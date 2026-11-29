import Foundation
import Testing
@testable import Tend

private let mac = TendFleetHostIdentity(alias: "mac", local: true, state: "online", mode: "local")
private let mini = TendFleetHostIdentity(alias: "mini", local: false, state: "online", mode: "control")

private func question(
    _ id: String,
    host: TendFleetHostIdentity = mac,
    workID: String? = nil,
    asker: String? = nil,
    evidence: [[String: Any]] = []
) throws -> FleetDecision {
    var object: [String: Any] = [
        "request_id": id, "body": "Which way?", "from_session_id": "s-\(id)", "from_pane": "%1",
        "created_at": "2026-11-29T01:00:00Z",
    ]
    if let workID { object["work_id"] = workID }
    if !evidence.isEmpty { object["decision"] = ["evidence": evidence] }
    let entry = try JSONDecoder().decode(TendHumanRequestEntry.self, from: JSONSerialization.data(withJSONObject: object))
    var decision = FleetDecision(humanRequest: entry, host: host)
    decision.askerAgentID = asker
    return decision
}

@Suite struct TaskResultTests {
    @Test func aTaskOwnsItsAgentsDecisionsAndItsWorkIDOnItsHosts() throws {
        let byAgent = try question("a", asker: "mac:agent-1")
        let byWork = try question("w", workID: "TASK-FIX-1A2B3C4D")
        let sameIDElsewhere = try question("x", host: mini, workID: "TASK-FIX-1A2B3C4D")
        let otherWork = try question("o", workID: "TASK-OTHER-00000000")
        let unrelated = try question("u", asker: "mac:agent-9")
        let mine = TaskResult.decisions(
            in: [byAgent, byWork, sameIDElsewhere, otherWork, unrelated],
            agentIDs: ["mac:agent-1"],
            workID: "TASK-FIX-1A2B3C4D",
            hostAliases: ["mac"]
        )
        #expect(mine.map(\.id) == [byAgent.id, byWork.id])
    }

    @Test func aTaskWithoutWorkMatchesByAgentOnly() throws {
        let recorded = try question("w", workID: "storage")
        let mine = TaskResult.decisions(in: [recorded], agentIDs: [], workID: nil, hostAliases: ["mac"])
        #expect(mine.isEmpty)
    }

    @Test func questionsNobodyCanAnswerStayFolded() throws {
        var folded = try question("f", asker: "mac:agent-1")
        folded.unanswerable = TendUnanswerable(cause: .ended, episode: "e1", since: "2026-11-29T01:00:00Z")
        let mine = TaskResult.decisions(in: [folded], agentIDs: ["mac:agent-1"], workID: nil, hostAliases: ["mac"])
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
            let output = await git.run(args, in: root.path, limit: 64 * 1024, timeout: 10, indexFile: scratch ? index : nil)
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
        let stagedBefore = try await run(["diff", "--cached", "--name-only"])

        let source = ChangesSource(hostAlias: "mac", isLocal: true, path: root.path)
        guard case .loaded(let summary) = await TaskChangesSummaryModel.read(source, start: TaskStart(snapshot: snapshot, branch: "main")) else {
            Issue.record("no summary")
            return
        }
        #expect(summary.sinceTaskStart)
        #expect(summary.branch == "main")
        #expect(summary.movedTo == nil)
        #expect(summary.files == 3)
        #expect(summary.added == 4)
        #expect(summary.deleted == 0)
        // The person's own index is left as it was.
        #expect(try await run(["diff", "--cached", "--name-only"]) == stagedBefore)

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
        #expect(plain.files == 3)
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
