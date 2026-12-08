import XCTest
@testable import Tend

/// A task's result next to its conversation (APPROACHABLE P3): which
/// questions and results are a unit's own (the web's `taskDecisions`), and
/// what a result changed (`GET …/reviews/{id}/evidence`), read once per
/// host and review and worded as the web words it.
@MainActor
final class ResultChangesTests: XCTestCase {
    override class func setUp() {
        DashboardClient.testProtocolClasses = [StubProtocol.self]
    }

    override func setUp() {
        StubProtocol.reset()
        CredentialStore.clear()
    }

    override func tearDown() {
        CredentialStore.clear()
    }

    // MARK: Fixtures

    private func unit(_ json: String) throws -> BoardUnit {
        try JSONDecoder().decode(BoardUnit.self, from: Data(json.utf8))
    }

    private func decision(_ json: String, host: String = "mba", local: Bool = true) throws -> PendingDecision {
        let item = try JSONDecoder().decode(TendPendingItem.self, from: Data(json.utf8))
        return PendingDecision(item, host: host, hostIsLocal: local, decidable: true)
    }

    /// A review whose target is `target` (a JSON object).
    private func review(_ id: String, _ target: String, host: String = "mba", local: Bool = true) throws -> PendingDecision {
        try decision(#"{"kind": "review", "id": "\#(id)", "target": \#(target), "generation": 1, "summary": "\#(id)", "requested_by": {"kind": "agent"}}"#, host: host, local: local)
    }

    /// A question from `session`, with `extra` fields.
    private func question(_ id: String, session: String, extra: String = "", host: String = "mba", local: Bool = true) throws -> PendingDecision {
        try decision(#"{"kind": "human_request", "request_id": "\#(id)", "body": "\#(id)", "from_session_id": "\#(session)", "from_pane": "%1", "created_at": "2026-11-30T00:00:00Z"\#(extra)}"#, host: host, local: local)
    }

    private func id(_ decision: PendingDecision) -> String {
        switch decision.kind {
        case .question(let entry): entry.requestID
        case .result(let item): item.id
        case .waiting(let entry): entry.sessionID
        }
    }

    private static let workUnit = #"{"id": "work:A/build", "lane": "finished", "source": {"kind": "work", "workspace": "A", "work": "build"}, "host_aliases": ["mba"], "agents": [{"host": "mba", "session_id": "s1"}], "helpers": [{"host": "mba", "session_id": "h1"}]}"#

    // MARK: Matching

    func testABoardUnitReadsItsSourceLeniently() throws {
        let work = try unit(Self.workUnit)
        XCTAssertEqual(work.source, BoardSource(kind: "work", workspace: "A", work: "build"))
        XCTAssertNil(try unit(#"{"id": "u"}"#).source, "an older tendd sends none")
        XCTAssertNil(try unit(#"{"id": "u", "source": "work"}"#).source, "a shape this app cannot read is none")
        XCTAssertEqual(try unit(#"{"id": "u", "source": {"kind": "work", "work": 7}}"#).source?.work, "7")
    }

    /// The web's own case (dashboard-home-page.test.mjs, "taskDecisions"),
    /// with questions and a helper as well.
    func testAWorkIdNeedsItsWorkspaceOrTheTasksOwnAsker() throws {
        let work = try unit(Self.workUnit)
        let all = [
            try review("exact", #"{"kind": "work", "workspace": "A", "work": "build"}"#),
            try review("otherWs", #"{"kind": "work", "workspace": "B", "work": "build", "session_id": "s1"}"#),
            try review("legacyMine", #"{"kind": "work", "work": "build", "session_id": "s1"}"#),
            try review("legacyOther", #"{"kind": "work", "work": "build", "session_id": "s2"}"#),
            try review("otherWork", #"{"kind": "work", "workspace": "A", "work": "ship", "session_id": "s1"}"#),
            try review("otherHost", #"{"kind": "work", "workspace": "A", "work": "build"}"#, host: "mini", local: false),
            try review("bySession", #"{"kind": "session", "session_id": "s1"}"#),
            try review("byHelper", #"{"kind": "session", "session_id": "h1"}"#),
            try review("sameSessionOtherHost", #"{"kind": "session", "session_id": "s1"}"#, host: "mini", local: false),
            try review("someoneElse", #"{"kind": "session", "session_id": "s9"}"#),
            try question("qWork", session: "s9", extra: #", "work_id": "build", "workspace_id": "A""#),
            try question("qOtherWs", session: "s1", extra: #", "work_id": "build", "workspace_id": "B""#),
            try question("qMine", session: "s1"),
            try question("qFolded", session: "s1", extra: #", "unanswerable": {"cause": "ended", "episode": "e1", "since": "2026-11-30T00:00:00Z"}"#),
            try decision(#"{"kind": "agent_waiting", "session_id": "s1", "agent_kind": "codex", "state": "waiting_input", "since": "2026-11-30T00:00:00Z"}"#),
        ]
        XCTAssertEqual(work.ownDecisions(all).map(id), ["exact", "legacyMine", "bySession", "byHelper", "qWork", "qMine"])
    }

    func testAUnitWithNoHostsTakesOnlyALocalDecisionNamingItsWork() throws {
        let work = try unit(#"{"id": "work:A/build", "source": {"kind": "work", "workspace": "A", "work": "build"}}"#)
        XCTAssertTrue(work.hosts.isEmpty)
        let all = [
            try review("local", #"{"kind": "work", "workspace": "A", "work": "build"}"#),
            try review("remote", #"{"kind": "work", "workspace": "A", "work": "build"}"#, host: "mini", local: false),
        ]
        XCTAssertEqual(work.ownDecisions(all).map(id), ["local"])
    }

    func testAUnitThatIsNoWorkTakesOnlyItsAgentsDecisionsWithoutAWorkId() throws {
        let agent = try unit(#"{"id": "agent:mba:s1", "source": {"kind": "agent"}, "agents": [{"host": "mba", "session_id": "s1"}]}"#)
        let noSource = try unit(#"{"id": "agent:mba:s1", "agents": [{"host": "mba", "session_id": "s1"}]}"#)
        let all = [
            try review("namesWork", #"{"kind": "work", "work": "build", "session_id": "s1"}"#),
            try review("bySession", #"{"kind": "session", "session_id": "s1"}"#),
        ]
        XCTAssertEqual(agent.ownDecisions(all).map(id), ["bySession"])
        XCTAssertEqual(noSource.ownDecisions(all).map(id), ["bySession"])
    }

    // MARK: Evidence

    private static let available = #"""
    {"review_id": "rv_task", "host": "mba", "status": "available",
     "base_revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "revision": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
     "summary": {"files": 3, "added": 7, "deleted": 1, "binary": 1},
     "files": [{"path": "src/login.rs", "status": "M", "added": 5, "deleted": 1},
               {"path": "docs/new.md", "old_path": "docs/old.md", "status": "R", "added": 2, "deleted": 0},
               {"path": "logo.png", "status": "A"},
               {"status": "M"}],
     "patch_digest": "0123456789abcdef", "files_omitted": 3, "private_paths_omitted": 1,
     "diff": "diff --git a/src/login.rs b/src/login.rs\n+**not markdown**", "truncated": true}
    """#

    func testAnAvailableDiffDecodes() throws {
        let evidence = try JSONDecoder().decode(ReviewEvidence.self, from: Data(Self.available.utf8))
        XCTAssertTrue(evidence.available)
        XCTAssertEqual(evidence.reviewID, "rv_task")
        XCTAssertEqual(evidence.summary, ReviewEvidence.Summary(files: 3, added: 7, deleted: 1, binary: 1))
        // A file without a path is dropped, never fatal.
        XCTAssertEqual(evidence.files.map(\.name), ["src/login.rs", "docs/old.md → docs/new.md", "logo.png"])
        XCTAssertEqual(evidence.files.map(\.status), ["M", "R", "A"])
        XCTAssertEqual(evidence.files.map(\.counts), ["+5 −1", "+2 −0", nil])
        XCTAssertEqual(evidence.filesOmitted, 3)
        XCTAssertEqual(evidence.privatePathsOmitted, 1)
        XCTAssertEqual(evidence.diff, "diff --git a/src/login.rs b/src/login.rs\n+**not markdown**")
        XCTAssertTrue(evidence.truncated)
    }

    func testAnUnavailableDiffSaysTheHostsOwnWordsWhateverTheReason() throws {
        let known = try JSONDecoder().decode(ReviewEvidence.self, from: Data(#"{"review_id": "rv_1", "host": "mba", "status": "unavailable", "reason": "no_checkout_record", "message": "This review has no recorded task checkout."}"#.utf8))
        XCTAssertFalse(known.available)
        XCTAssertEqual(known.reason, "no_checkout_record")
        XCTAssertEqual(known.unavailableText, "This review has no recorded task checkout.")
        XCTAssertEqual(known.summary, ReviewEvidence.Summary())
        XCTAssertTrue(known.files.isEmpty)
        let unknown = try JSONDecoder().decode(ReviewEvidence.self, from: Data(#"{"review_id": "rv_1", "host": "mba", "status": "unavailable", "reason": "a_reason_from_the_future", "message": "Not yet."}"#.utf8))
        XCTAssertEqual(unknown.reason, "a_reason_from_the_future")
        XCTAssertEqual(unknown.unavailableText, "Not yet.")
        // Without a message, the reason; an unknown status is not available.
        let bare = try JSONDecoder().decode(ReviewEvidence.self, from: Data(#"{"status": "pending", "reason": "later", "summary": "odd", "files": 3}"#.utf8))
        XCTAssertFalse(bare.available)
        XCTAssertEqual(bare.unavailableText, "later")
    }

    func testTheSummaryIsWordedAsTheWebWordsIt() throws {
        let evidence = try JSONDecoder().decode(ReviewEvidence.self, from: Data(Self.available.utf8))
        XCTAssertEqual(evidence.summaryText, "3 files · +7 −1")
        XCTAssertEqual(evidence.binaryText, "1 binary")
        XCTAssertEqual(evidence.sourceText(fallbackHost: "x"), "Filed patch 0123456789ab on mba")
        XCTAssertEqual(evidence.filesOmittedText, "3 more files not listed")
        XCTAssertEqual(evidence.privatePathsText, "1 path changed before the task started is left out")
        let one = try JSONDecoder().decode(ReviewEvidence.self, from: Data(#"{"status": "available", "revision": "abc", "summary": {"files": 1, "added": 3, "deleted": 0, "binary": 0}, "files_omitted": 1, "private_paths_omitted": 2}"#.utf8))
        XCTAssertEqual(one.summaryText, "1 file · +3 −0")
        XCTAssertNil(one.binaryText)
        XCTAssertEqual(one.sourceText(fallbackHost: "mini"), "No bound patch · On mini at abc")
        XCTAssertEqual(one.filesOmittedText, "1 more file not listed")
        XCTAssertEqual(one.privatePathsText, "2 paths changed before the task started are left out")
        let none = try JSONDecoder().decode(ReviewEvidence.self, from: Data(#"{"status": "available"}"#.utf8))
        XCTAssertEqual(none.summaryText, "0 files · +0 −0")
        XCTAssertNil(none.filesOmittedText)
        XCTAssertNil(none.privatePathsText)
    }

    // MARK: Reading it once

    private func pair(_ scope: DeviceScope = .decide) -> AppModel {
        let origin = try! ServerOrigin(parsing: "https://tend.test")
        CredentialStore.save(Pairing(origin: origin, device: PairedDevice(id: "dev_1", name: "phone"), token: "tdv_x", scope: scope))
        return AppModel()
    }

    private var evidenceReads: Int { StubProtocol.seen.filter { $0.hasSuffix("/evidence") }.count }

    /// Ask for a read and wait for it, if one started.
    private func load(_ model: AppModel, _ decision: PendingDecision, retry: Bool = false) async {
        await model.loadEvidence(decision, retry: retry)?.value
    }

    private func phase(_ model: AppModel, _ decision: PendingDecision) -> EvidenceEntry.Phase? {
        model.evidenceEntry(decision)?.phase
    }

    private static func queue(mini: Bool?) -> String {
        let section = mini.map { #",{"alias":"mini","local":false,"control":\#($0),"queue":{"items":[]}}"# } ?? ""
        return #"{"hosts":[{"alias":"mba","local":true,"control":true,"queue":{"items":[]}}\#(section)]}"#
    }

    /// A decide-only model whose queue lists `mini` (in control mode
    /// unless `mini` says otherwise; absent for nil).
    private func queueModel(mini: Bool? = true) async -> AppModel {
        StubProtocol.on("/api/decisions", .init(status: 200, body: Self.queue(mini: mini)))
        let model = pair()
        await model.refresh()
        return model
    }

    private func remote(_ id: String = "rv_1") throws -> PendingDecision {
        try review(id, #"{"kind": "session", "session_id": "s1"}"#, host: "mini", local: false)
    }

    private func local(_ id: String = "rv_1") throws -> PendingDecision {
        try review(id, #"{"kind": "session", "session_id": "s1"}"#)
    }

    func testEvidenceIsReadOncePerHostAndReviewFromTheHostThatHoldsIt() async throws {
        StubProtocol.on("/api/decisions/reviews/rv_task/evidence", .init(status: 200, body: Self.available))
        let model = await queueModel()
        let here = try local("rv_task")
        await load(model, here)
        await load(model, here)
        let there = try remote("rv_task")
        await load(model, there)
        XCTAssertEqual(StubProtocol.queries.filter { $0.hasPrefix("/api/decisions/reviews/") }, [
            "/api/decisions/reviews/rv_task/evidence?",
            "/api/decisions/reviews/rv_task/evidence?host=mini",
        ])
        XCTAssertEqual(StubProtocol.authorized.last?.token, "tdv_x")
        guard case .read(let read)? = phase(model, here) else { return XCTFail("not read") }
        XCTAssertEqual(read.summaryText, "3 files · +7 −1")
        XCTAssertNotNil(phase(model, there))
        XCTAssertNil(model.evidenceEntry(try question("q", session: "s1")), "only a result has changes")
    }

    /// The view asks again while a read is out (a redraw, a second
    /// screen): still one request, and it ends read.
    func testASecondAskDuringADelayedReadIsTheSameRead() async throws {
        StubProtocol.on("/api/decisions/reviews/rv_1/evidence", .init(status: 200, body: Self.available, delay: 0.3))
        let model = await queueModel()
        let result = try local()
        let first = model.loadEvidence(result)
        XCTAssertEqual(phase(model, result), .loading)
        try? await Task.sleep(nanoseconds: 50_000_000)
        XCTAssertNil(model.loadEvidence(result), "no second read while one is out")
        XCTAssertNil(model.loadEvidence(result, retry: true), "nor on Retry")
        await first?.value
        XCTAssertEqual(evidenceReads, 1)
        guard case .read(let read)? = phase(model, result), read.available else { return XCTFail("not read") }
    }

    func testARefusalIsShownInItsOwnWordsAndReadAgainOnlyOnRetry() async throws {
        StubProtocol.on("/api/decisions/reviews/rv_1/evidence",
                        .init(status: 403, body: #"{"error":"mini is observe-only for this dashboard"}"#),
                        .init(status: 200, body: Self.available))
        let model = await queueModel()
        let result = try remote()
        await load(model, result)
        XCTAssertEqual(phase(model, result), .failed("mini is observe-only for this dashboard"))
        XCTAssertNotNil(model.pairing, "a 403 is not a sign-out")
        await load(model, result)
        XCTAssertEqual(evidenceReads, 1, "no read again by itself")
        await load(model, result, retry: true)
        guard case .read? = phase(model, result) else { return XCTFail("not read on retry") }
    }

    // MARK: Reading on tap, transient reasons, access, control

    func testOnlyATasksOwnResultReadsItsChangesByItself() throws {
        let result = try local()
        // Your turn lists results: their changes are read on View changes.
        XCTAssertFalse(DecisionWithChanges(decision: result).autoLoad)
        XCTAssertTrue(DecisionWithChanges(decision: result, autoLoad: true).autoLoad)
    }

    private static let busy = #"{"review_id": "rv_1", "host": "mba", "status": "unavailable", "reason": "busy", "message": "The source host is already reading diffs. Try again."}"#

    func testATransientReasonOffersASecondReadAndAGoodReadStaysOne() async throws {
        for reason in ["busy", "timed_out", "host_unreachable"] {
            let read = try JSONDecoder().decode(ReviewEvidence.self, from: Data(#"{"status": "unavailable", "reason": "\#(reason)", "message": "m"}"#.utf8))
            XCTAssertTrue(read.transient, reason)
        }
        for reason in ["no_checkout_record", "too_large", "a_reason_from_the_future"] {
            let read = try JSONDecoder().decode(ReviewEvidence.self, from: Data(#"{"status": "unavailable", "reason": "\#(reason)", "message": "m"}"#.utf8))
            XCTAssertFalse(read.transient, reason)
        }
        XCTAssertFalse(try JSONDecoder().decode(ReviewEvidence.self, from: Data(Self.available.utf8)).transient)

        StubProtocol.on("/api/decisions/reviews/rv_1/evidence", .init(status: 200, body: Self.busy), .init(status: 200, body: Self.available))
        let model = await queueModel()
        let result = try local()
        await load(model, result)
        await load(model, result)
        XCTAssertEqual(evidenceReads, 1, "busy is shown, not read again by itself")
        XCTAssertEqual(model.evidenceEntry(result)?.retryable, true)
        guard case .read(let busy)? = phase(model, result) else { return XCTFail("not read") }
        XCTAssertEqual(busy.unavailableText, "The source host is already reading diffs. Try again.")
        await load(model, result, retry: true)
        XCTAssertEqual(evidenceReads, 2)
        guard case .read(let good)? = phase(model, result), good.available else { return XCTFail("not read on retry") }
        XCTAssertEqual(model.evidenceEntry(result)?.retryable, false)
        await load(model, result, retry: true)
        XCTAssertEqual(evidenceReads, 2, "a good read stays one read")
    }

    func testAReadInFlightNeverLandsAfterSignOut() async throws {
        StubProtocol.on("/api/decisions/reviews/rv_1/evidence", .init(status: 200, body: Self.available, delay: 0.4))
        let model = await queueModel()
        let result = try local()
        let read = model.loadEvidence(result)
        XCTAssertEqual(phase(model, result), .loading)
        model.forgetLocally()
        XCTAssertNil(phase(model, result))
        await read?.value
        XCTAssertNil(phase(model, result), "the late reply was dropped")
    }

    func testANarrowerScopeClearsTheChangesAndDropsReadsInFlightEvenALate401() async throws {
        StubProtocol.on("/api/decisions/reviews/rv_1/evidence", .init(status: 200, body: Self.available))
        StubProtocol.on("/api/decisions/reviews/rv_2/evidence", .init(status: 200, body: Self.available, delay: 0.4))
        StubProtocol.on("/api/decisions/reviews/rv_3/evidence", .init(status: 401, body: #"{"error":"unknown device"}"#, delay: 0.4))
        StubProtocol.on("/api/device", .init(status: 200, body: #"{"device":{"id":"dev_1","name":"phone"},"scope":["decide"]}"#))
        StubProtocol.on("/api/decisions", .init(status: 200, body: #"{"hosts":[]}"#))
        let model = pair(.operate)
        let done = try local("rv_1")
        let late = try local("rv_2")
        let refused = try local("rv_3")
        await load(model, done)
        XCTAssertNotNil(phase(model, done))
        let reads = [model.loadEvidence(late), model.loadEvidence(refused)]
        try? await Task.sleep(nanoseconds: 100_000_000)
        await model.refreshDevice()
        XCTAssertFalse(model.operates, "the dashboard narrowed the device")
        for read in reads { await read?.value }
        XCTAssertNil(phase(model, done), "what was read before is gone")
        XCTAssertNil(phase(model, late), "the late reply was dropped")
        XCTAssertNil(phase(model, refused), "the late 401 was dropped")
        XCTAssertNotNil(model.pairing, "a superseded 401 never signs the device out")
    }

    func testAnObservedHostsChangesAreNeverReadAndLeaveWithControl() async throws {
        StubProtocol.on("/api/decisions", .init(status: 200, body: Self.queue(mini: true)), .init(status: 200, body: Self.queue(mini: false)))
        StubProtocol.on("/api/decisions/reviews/rv_1/evidence", .init(status: 200, body: Self.available))
        let model = pair()
        await model.refresh()
        let result = try remote()
        XCTAssertTrue(model.evidenceAllowed(result))
        await load(model, result)
        XCTAssertNotNil(phase(model, result))
        // The host is now observed only: its diff leaves, and is not read.
        await model.refresh()
        XCTAssertFalse(model.evidenceAllowed(result))
        XCTAssertNil(phase(model, result))
        await load(model, result, retry: true)
        XCTAssertEqual(evidenceReads, 1)
        XCTAssertNil(phase(model, result))
        // This host is always read.
        XCTAssertTrue(model.evidenceAllowed(try local("rv_2")))
    }

    func testAHostGoneFromTheQueueLosesItsChangesAndIsReadAgainWhenBack() async throws {
        StubProtocol.on("/api/decisions",
                        .init(status: 200, body: Self.queue(mini: true)),
                        .init(status: 200, body: Self.queue(mini: nil)),
                        .init(status: 500, body: #"{"error":"down"}"#),
                        .init(status: 200, body: Self.queue(mini: true)))
        StubProtocol.on("/api/decisions/reviews/rv_1/evidence", .init(status: 200, body: Self.available))
        let model = pair()
        let result = try remote()
        XCTAssertFalse(model.evidenceAllowed(result), "a host nothing lists is not read")
        XCTAssertNil(model.loadEvidence(result))
        await model.refresh()
        await load(model, result)
        XCTAssertNotNil(phase(model, result))
        // Gone from the queue: not in control now, and nothing kept.
        await model.refresh()
        XCTAssertFalse(model.evidenceAllowed(result))
        XCTAssertNil(phase(model, result))
        // A failed read is not an empty roster: the last one stands.
        await model.refresh()
        XCTAssertNotNil(model.problem)
        XCTAssertFalse(model.evidenceAllowed(result))
        // Back in control: read again.
        await model.refresh()
        XCTAssertTrue(model.evidenceAllowed(result))
        await load(model, result)
        XCTAssertEqual(evidenceReads, 2)
        guard case .read? = phase(model, result) else { return XCTFail("not read again") }
    }

    func testWithoutHostAliasesAHelpersHostCounts() throws {
        let work = try unit(#"{"id": "work:A/build", "source": {"kind": "work", "workspace": "A", "work": "build"}, "agents": [{"host": "mba", "session_id": "s1"}], "helpers": [{"host": "mini", "session_id": "h1"}]}"#)
        let all = [
            try review("onHelperHost", #"{"kind": "work", "workspace": "A", "work": "build"}"#, host: "mini", local: false),
            try review("elsewhere", #"{"kind": "work", "workspace": "A", "work": "build"}"#, host: "pi", local: false),
        ]
        XCTAssertEqual(work.ownDecisions(all).map(id), ["onHelperHost"])
    }
}
