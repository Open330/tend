// A pretend fleet for trying Tend Chat before pairing (and for screenshots):
// four computers, six helpers in every state. It answers as the dashboard
// would, as /api/device/fleet JSON, so the same FleetFeed rules read it.
import Foundation

@MainActor
final class DemoFleet {
    private var hosts: [[String: Any]]
    private var counter = 0

    init(now: Date = Date()) {
        func at(_ minutesAgo: Double) -> String { Self.iso(now.addingTimeInterval(-minutesAgo * 60)) }
        func agent(_ id: String, _ kind: String, _ cwd: String, _ title: String, state: String, prompt: String, response: String? = nil, notification: String? = nil, awaiting: Bool = false, recap: String? = nil, minutes: Double, pane: String, session: String) -> [String: Any] {
            var record: [String: Any] = [
                "agent_session_id": id, "kind": kind, "cwd": cwd, "ai_title": title, "state": state,
                "last_prompt": prompt, "state_entered_at": at(minutes), "last_activity_at": at(minutes), "pane": pane,
                "tmux_session": session,
            ]
            if let response { record["last_response"] = response; record["last_response_at"] = at(minutes) }
            if let notification { record["last_notification"] = notification }
            if awaiting { record["awaiting_reply"] = ["since": at(minutes)] }
            if let recap { record["recap"] = recap }
            return record
        }
        hosts = [
            ["alias": "mini", "local": false, "state": "online", "remote": ["agents": [
                agent("demo-cache", "claude_code", "/work/billing-api", String(localized: "Cache warm-up in half"), state: "idle",
                      prompt: String(localized: "Cut the cache warm-up time in half"),
                      response: String(localized: "Done. Warm-up now loads the hot keys first and the rest in the background: **41 s → 17 s** on the staging snapshot.\n\nPR: https://github.com/Open330/tend/pull/842\nBench notes: https://claude.ai/public/artifacts/cache-warmup-bench"),
                      recap: String(localized: "Measured the warm-up on the staging snapshot, found it loaded every key in one pass, and split it: hot keys first, the rest in the background. Opened PR #842 with the bench notes."), minutes: 7, pane: "%2", session: "billing-api"),
                agent("demo-refund", "codex", "/work/billing-api", String(localized: "Refund idempotency keys"), state: "working",
                      prompt: String(localized: "Add idempotency keys to the refund endpoint"), recap: String(localized: "Adding an Idempotency-Key header to POST /refunds: replays return the stored result, a changed body is refused. Handler done, writing the migration now."), minutes: 3, pane: "%5", session: "billing-api"),
                agent("demo-docs", "claude_code", "/work/tend", String(localized: "Retry path docs"), state: "idle",
                      prompt: String(localized: "Write the retry path into docs/IPC.md"),
                      response: String(localized: "Wrote the retry section in docs/IPC.md."), recap: String(localized: "Documented how a failed send is retried in docs/IPC.md, with the backoff table."), minutes: 60 * 20, pane: "%7", session: "tend"),
            ]]],
            ["alias": "mbp", "local": false, "state": "online", "remote": ["agents": [
                agent("demo-migrate", "claude_code", "/work/tend", String(localized: "Storage migration rollout"), state: "idle",
                      prompt: String(localized: "Roll out the storage migration"),
                      notification: String(localized: "Tests pass on the new storage. How should I ship it?\n\n1. Behind a flag\n2. On for everyone\n3. Wait for the perf run"),
                      awaiting: true, recap: String(localized: "Moved reads and writes to the new storage behind storage_v2; all tests pass. Waiting for you to choose how to ship it."), minutes: 12, pane: "%3", session: "tend"),
                agent("demo-review", "codex", "/work/tend", String(localized: "Review the storage migration"), state: "idle",
                      prompt: String(localized: "Review the storage migration before it ships"),
                      response: String(localized: "Reviewed the storage_v2 change: reads and writes are covered, one missing index on sessions.updated_at (left a comment)."),
                      recap: String(localized: "Reviewed the storage migration next to it; one missing index flagged on the PR."), minutes: 25, pane: "%4", session: "tend"),
                agent("demo-hero", "claude_code", "/work/site", String(localized: "Landing page hero"), state: "working",
                      prompt: String(localized: "Refresh the landing page hero with the new blob mascot"), recap: String(localized: "Rewriting the landing page hero around the blob mascot and checking it on a phone-sized viewport."), minutes: 2, pane: "%9", session: "site"),
            ]]],
            ["alias": "studio", "local": false, "state": "online", "remote": ["agents": []]],
            ["alias": "linux-box", "local": false, "state": "offline", "remote": ["agents": [
                agent("demo-backup", "codex", "/srv/backup", String(localized: "Nightly backup check"), state: "working",
                      prompt: String(localized: "Check last night's backups"), recap: String(localized: "Checking that last night's backups finished and restore cleanly. Its computer went offline mid-check."), minutes: 95, pane: "%1", session: "ops"),
            ]]],
        ]
    }

    /// The fleet as it stands, to pick up where it was after a relaunch.
    func archive() -> Data? {
        try? JSONSerialization.data(withJSONObject: ["hosts": hosts, "counter": counter, "version": Self.version])
    }

    convenience init?(restoring data: Data?) {
        guard let data, let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let hosts = object["hosts"] as? [[String: Any]],
              object["version"] as? Int == Self.version else { return nil }
        self.init()
        self.hosts = hosts
        counter = object["counter"] as? Int ?? 0
    }

    /// The project folders each computer may start work in.
    func projects(on host: String) -> [String] {
        switch host {
        case "mini": ["billing-api", "tend"]
        case "mbp": ["tend", "site"]
        default: ["site"]
        }
    }

    /// Bumped when the pretend fleet changes shape (2: helpers in sessions).
    static let version = 2

    static func iso(_ date: Date) -> String {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return formatter.string(from: date)
    }

    func snapshot() -> WireFleet {
        let data = try! JSONSerialization.data(withJSONObject: ["hosts": hosts])
        return try! JSONDecoder().decode(WireFleet.self, from: data)
    }

    private func update(_ sessionID: String, _ change: (inout [String: Any]) -> Void) {
        for hostIndex in hosts.indices {
            guard var remote = hosts[hostIndex]["remote"] as? [String: Any], var agents = remote["agents"] as? [[String: Any]] else { continue }
            if let index = agents.firstIndex(where: { $0["agent_session_id"] as? String == sessionID }) {
                change(&agents[index])
                remote["agents"] = agents
                hosts[hostIndex]["remote"] = remote
                return
            }
        }
    }

    func isWorking(_ sessionID: String) -> Bool {
        for host in hosts {
            let agents = (host["remote"] as? [String: Any])?["agents"] as? [[String: Any]] ?? []
            if let agent = agents.first(where: { $0["agent_session_id"] as? String == sessionID }) {
                return agent["state"] as? String == "working"
            }
        }
        return false
    }

    /// A follow-up arrives: the helper starts on it.
    func receive(_ sessionID: String, text: String) {
        let now = Self.iso(Date())
        update(sessionID) { agent in
            agent["state"] = "working"
            agent["last_prompt"] = text
            agent["state_entered_at"] = now
            agent.removeValue(forKey: "awaiting_reply")
            agent.removeValue(forKey: "last_notification")
        }
    }

    /// …and a moment later answers.
    func finish(_ sessionID: String, reply: String) {
        let now = Self.iso(Date())
        update(sessionID) { agent in
            agent["state"] = "idle"
            agent["last_response"] = reply
            agent["last_response_at"] = now
            agent["state_entered_at"] = now
        }
    }

    /// A new task on a computer: a new helper.
    func start(on host: String, project: String = "tend", request: String) -> String {
        counter += 1
        let id = "demo-new-\(counter)"
        let now = Self.iso(Date())
        for index in hosts.indices where hosts[index]["alias"] as? String == host {
            var remote = hosts[index]["remote"] as? [String: Any] ?? [:]
            var agents = remote["agents"] as? [[String: Any]] ?? []
            agents.append([
                "agent_session_id": id, "kind": "claude_code", "cwd": "/work/\(project)", "state": "working",
                "ai_title": String(request.prefix(60)), "last_prompt": request, "state_entered_at": now, "pane": "%\(20 + counter)", "tmux_session": project,
            ])
            remote["agents"] = agents
            hosts[index]["remote"] = remote
        }
        return id
    }

    func reply(to text: String, helper: Helper) -> String {
        let lower = text.lowercased()
        if helper.sessionID == "demo-migrate", (lower.contains("flag") || lower.contains("플래그")) {
            return String(localized: "Shipped behind `storage_v2`. It's on for the team workspace only; flip it in Settings → Flags when you're ready.\n\nRollout checklist: https://claude.ai/public/artifacts/storage-rollout")
        }
        if lower.contains("test") || lower.contains("테스트") {
            return String(localized: "Added tests for it. All 214 pass.")
        }
        if lower.contains("pr") {
            return String(localized: "Opened the PR: https://github.com/Open330/tend/pull/\(843 + counter)")
        }
        return String(localized: "Done: \(text.firstLine ?? text). Anything else?")
    }

    func capture(_ helper: Helper) -> String {
        switch helper.sessionID {
        case "demo-refund":
            return """
            ⏺ Reading src/refund/handler.rs
            ⏺ Update(src/refund/handler.rs)
              ⎿  +  let key = req.header("Idempotency-Key")?;
              ⎿  +  if let Some(done) = store.replay(&key).await? { return Ok(done) }
            ⏺ Bash(cargo test -p billing refund)
              ⎿  running 18 tests
              ⎿  test refund::replays_same_key ... ok
              ⎿  test refund::rejects_changed_body ... ok
            ✻ Writing the migration for idempotency_keys…
            """
        case "demo-hero":
            return """
            ⏺ Bash(npx playwright screenshot http://localhost:5173 hero.png)
              ⎿  Screenshot saved
            ⏺ Update(src/components/Hero.tsx)
              ⎿  -  <h1>Run your agents</h1>
              ⎿  +  <h1>Your agents, one chat away</h1>
            ✻ Checking the hero on a phone-sized viewport…
            """
        default:
            return "⏺ \(helper.title)\n  ⎿  \(helper.lastResponse?.firstLine ?? "Waiting for the next instruction.")\n\n> "
        }
    }

    /// The landing-page helper drives a browser; the others do not.
    func browser(_ helper: Helper) -> (url: URL, title: String)? {
        guard helper.sessionID == "demo-hero" else { return nil }
        return (URL(string: "http://localhost:5173/")!, "Tend — Your agents, one chat away")
    }
}
