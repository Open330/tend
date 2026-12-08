import XCTest
@testable import Tend

/// Questions nobody can answer (docs/proposals/STALE_QUESTIONS.md) on the
/// phone: folded out of Your turn and the badge on the board and on the
/// queue, counted exactly, Keep and Close all sending the listed pairs,
/// Close all only where the paired host allows it, history with closures,
/// and an older dashboard read as before.
@MainActor
final class CantAnswerTests: XCTestCase {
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

    private static func question(_ id: String, unanswerable: String? = nil) -> String {
        let folded = unanswerable.map { #","unanswerable":\#($0)"# } ?? ""
        return #"{"kind":"human_request","request_id":"\#(id)","body":"\#(id)?","from_session_id":"s_\#(id)","from_pane":"%1","created_at":"2026-11-10T10:00:00Z","host":"here","actionable":true\#(folded)}"#
    }

    private static func board(close: Bool, flags: Bool = true) -> String {
        let hostFlags = flags ? #","subject_check":true,"close_unanswerable":\#(close),"unanswerable_count":4"# : ""
        let items = [
            question("live"),
            question("gone_a", unanswerable: #"{"cause":"pane_gone","episode":"ep_a","since":"2026-11-16T00:00:00Z"}"#),
            question("gone_b", unanswerable: #"{"cause":"replaced","episode":"ep_b","since":"2026-11-16T00:00:00Z"}"#),
        ].joined(separator: ",")
        return #"{"hosts":[{"alias":"here","local":true}],"decision_hosts":[{"alias":"here","local":true,"control":true,"truncated":true\#(hostFlags)}],"lanes":{"needs_you":{"groups":[{"items":[\#(items)]}]}}}"#
    }

    private static let homeDevice = #"{"device":{"id":"dev_1","name":"phone"},"scope":["operate"],"features":["home"]}"#
    private static let fleetJSON = #"{"hosts":[{"alias":"here","local":true,"state":"online","remote":{"agents":[]}}]}"#

    private func operateModel() -> AppModel {
        let origin = try! ServerOrigin(parsing: "https://tend.test")
        CredentialStore.save(Pairing(origin: origin, device: PairedDevice(id: "dev_1", name: "phone"), token: "tdv_x", scope: .operate))
        return AppModel()
    }

    private func decideModel() -> AppModel {
        let origin = try! ServerOrigin(parsing: "https://tend.test")
        CredentialStore.save(Pairing(origin: origin, device: PairedDevice(id: "dev_1", name: "phone"), token: "tdv_x"))
        return AppModel()
    }

    func testTheBoardFoldsThemOutOfYourTurnAndTheBadge() throws {
        let board = try JSONDecoder().decode(DeviceHome.self, from: Data(Self.board(close: false).utf8))
        XCTAssertEqual(board.decisions.map(\.title), ["live?"])
        XCTAssertEqual(board.cantAnswer.map(\.title), ["gone_a?", "gone_b?"])
        XCTAssertEqual(board.cantAnswer.first?.unanswerable?.cause, .paneGone)
        XCTAssertEqual(board.cantAnswerCount, 4, "the exact count, though only two are listed")
        XCTAssertEqual(FoldedLane(board, lane: .yourTurn).count, 1)
        // An older dashboard: no host flags, no count; what is listed still folds.
        let older = try JSONDecoder().decode(DeviceHome.self, from: Data(Self.board(close: false, flags: false).utf8))
        XCTAssertEqual(older.cantAnswerCount, 2)
        XCTAssertFalse(older.decisionHosts[0].subjectCheck)
    }

    /// Each host's exact count speaks for that host only: a lists 2 with
    /// exact 1, b lists 1 with exact 4, c lists 1 with none. 2 + 4 + 1.
    func testTheCountIsEachHostsFloorSummed() throws {
        let gone = #""unanswerable":{"cause":"ended","episode":"e","since":"2026-11-16T00:00:00Z"}"#
        let q = { (id: String, host: String) in
            #"{"kind":"human_request","request_id":"\#(id)","body":"\#(id)?","from_session_id":"s_\#(id)","from_pane":"%1","created_at":"2026-11-10T10:00:00Z","host":"\#(host)","actionable":true,\#(gone)}"#
        }
        let items = [q("a1", "a"), q("a2", "a"), q("b1", "b"), q("c1", "c")].joined(separator: ",")
        let hosts = #"[{"alias":"a","local":true,"subject_check":true,"unanswerable_count":1},{"alias":"b","subject_check":true,"unanswerable_count":4},{"alias":"c"}]"#
        let json = #"{"decision_hosts":\#(hosts),"lanes":{"needs_you":{"groups":[{"items":[\#(items)]}]}}}"#
        let board = try JSONDecoder().decode(DeviceHome.self, from: Data(json.utf8))
        XCTAssertEqual(board.cantAnswer.count, 4)
        XCTAssertEqual(board.cantAnswerCount, 7)
        // tendd's own count wins when it sends one.
        let counted = json.replacingOccurrences(of: #""lanes""#, with: #""counts":{"cant_answer":9},"lanes""#)
        XCTAssertEqual(try JSONDecoder().decode(DeviceHome.self, from: Data(counted.utf8)).cantAnswerCount, 9)
        // The same per-host floor on a decide-only device's queue.
        XCTAssertEqual(DeviceHome.cantAnswerFloor(listed: ["a", "a", "b", "c"], exact: [("a", 1), ("b", 4), ("c", 0)]), 7)
    }

    func testAMixedHostQueueCountsEachHostsFloor() async throws {
        let gone = #""unanswerable":{"cause":"ended","episode":"e","since":"2026-11-16T00:00:00Z"}"#
        let q = { (id: String) in
            #"{"kind":"human_request","request_id":"\#(id)","body":"\#(id)?","from_session_id":"s_\#(id)","from_pane":"%1","created_at":"2026-11-10T10:00:00Z",\#(gone)}"#
        }
        let queue = #"{"hosts":[{"alias":"a","local":true,"control":true,"subject_check":true,"queue":{"items":[\#(q("a1")),\#(q("a2"))],"unanswerable_count":1}},{"alias":"b","control":true,"subject_check":true,"queue":{"items":[\#(q("b1"))],"unanswerable_count":4}},{"alias":"c","control":true,"queue":{"items":[\#(q("c1"))]}}]}"#
        StubProtocol.on("/api/decisions", .init(status: 200, body: queue))
        let model = decideModel()
        await model.refresh()
        XCTAssertEqual(model.cantAnswer.count, 4)
        XCTAssertEqual(model.cantAnswerCount, 7)
    }

    func testAnOlderDaemonsQueueReadsAsBefore() throws {
        let json = #"{"hosts":[{"alias":"here","local":true,"control":true,"queue":{"items":[\#(Self.question("live")),\#(Self.question("old"))]}}]}"#
        struct Hosts: Decodable { let hosts: [HostQueue] }
        let hosts = try JSONDecoder().decode(Hosts.self, from: Data(json.utf8)).hosts
        XCTAssertEqual(PendingDecision.from(hosts[0]).filter { $0.unanswerable == nil }.count, 2)
        XCTAssertFalse(hosts[0].subjectCheck)
        XCTAssertEqual(hosts[0].queue.unanswerableCount, 0)
        // Only folded questions left: all clear, the group says the rest.
        let folded = #"{"hosts":[{"alias":"here","local":true,"control":true,"subject_check":true,"queue":{"items":[\#(Self.question("g", unanswerable: #"{"cause":"ended","episode":"e","since":"2026-11-16T00:00:00Z"}"#))],"unanswerable_count":1}}]}"#
        XCTAssertTrue(AppModel.allClear(try JSONDecoder().decode(Hosts.self, from: Data(folded.utf8)).hosts))
    }

    func testKeepSendsTheEpisodeAndCloseAllNeedsTheSwitch() async throws {
        StubProtocol.on("/api/device", .init(status: 200, body: Self.homeDevice))
        StubProtocol.on("/api/device/fleet", .init(status: 200, body: Self.fleetJSON))
        StubProtocol.on("/api/device/home", .init(status: 200, body: Self.board(close: false)), .init(status: 200, body: Self.board(close: true)))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
        StubProtocol.on("/api/decisions/keep", .init(status: 200, body: #"{"request_id":"gone_a","episode":"ep_a"}"#))
        StubProtocol.on("/api/decisions/close-unanswerable", .init(status: 200, body: #"{"closed":["gone_a"],"skipped":[{"request_id":"gone_b","reason":"kept"}]}"#))
        let model = operateModel()
        await model.refreshDevice()
        await model.refresh()
        XCTAssertEqual(model.actionableCount, 1, "the badge leaves them out")
        XCTAssertEqual(model.cantAnswerCount, 4)
        XCTAssertTrue(model.closable.isEmpty, "Close all hidden while the switch is off")
        let gone = try XCTUnwrap(model.cantAnswer.first)
        XCTAssertTrue(model.canKeep(gone))
        let kept = await model.keep(gone)
        XCTAssertTrue(kept)
        let keepBody = try XCTUnwrap(StubProtocol.bodies["/api/decisions/keep"])
        XCTAssertEqual(try JSONSerialization.jsonObject(with: keepBody) as? [String: String], ["request_id": "gone_a", "episode": "ep_a"])

        // The board now says the switch is on.
        XCTAssertEqual(model.closable.first?.decisions.count, 2)
        try await model.closeAll(XCTUnwrap(model.closable.element(at: 0), "model.closable has no item 0"))
        let closeBody = try XCTUnwrap(StubProtocol.bodies["/api/decisions/close-unanswerable"])
        let sent = try XCTUnwrap(JSONSerialization.jsonObject(with: closeBody) as? [String: Any])
        XCTAssertEqual(sent["by_label"] as? String, "ios")
        XCTAssertEqual(sent["items"] as? [[String: String]], [["request_id": "gone_a", "episode": "ep_a"], ["request_id": "gone_b", "episode": "ep_b"]])
        XCTAssertEqual(model.closeAllResult?.ok, false)
        XCTAssertEqual(model.closeAllResult?.text, "Closed 1 question. Skipped 1: gone_b (kept)")
        XCTAssertTrue(StubProtocol.queries.contains { $0.hasPrefix("/api/decisions/history?") && $0.contains("closures=true") })
    }

    func testTheQueueFoldsTooForADeviceThatOnlyDecides() async throws {
        let queue = #"{"hosts":[{"alias":"here","local":true,"control":true,"subject_check":true,"close_unanswerable":false,"queue":{"items":[\#(Self.question("live")),\#(Self.question("g", unanswerable: #"{"cause":"agent_exited","episode":"e","since":"2026-11-16T00:00:00Z"}"#))],"truncated":true,"unanswerable_count":3}}]}"#
        StubProtocol.on("/api/decisions", .init(status: 200, body: queue))
        let model = decideModel()
        await model.refresh()
        XCTAssertEqual(model.pending.map(\.title), ["live?"])
        XCTAssertEqual(model.actionableCount, 1)
        // The badge is Your turn without Can't be answered; the queue was
        // cut, so it may be more.
        XCTAssertEqual(model.badgeCount, 1)
        XCTAssertTrue(model.yourTurnMayBeMore)
        XCTAssertEqual(model.cantAnswer.map(\.title), ["g?"])
        XCTAssertEqual(model.cantAnswerCount, 3)
        XCTAssertTrue(model.canKeep(try XCTUnwrap(model.cantAnswer.element(at: 0), "model.cantAnswer has no item 0")))
        XCTAssertTrue(model.closable.isEmpty)
    }

    func testHistoryShowsClosuresWithWhy() throws {
        let json = #"""
        {"hosts":[{"alias":"here","local":true,"history":{"items":[
          {"kind":"closed_by_tend","request_id":"sys","body":"Recover?","from_session_id":"tend:peer-recovery","from_pane":"","created_at":"2026-11-17T00:00:00Z","system":true,"reason":"parent_missing","reason_text":"original request gone","closed_by":"daemon","closed_at":"2026-11-19T10:00:00Z"},
          {"kind":"human_answer","request_id":"g","body":"Deploy?","from_session_id":"s","from_pane":"%4","created_at":"2026-11-10T00:00:00Z","status":"declined","answer":"dismissed","answered_at":"2026-11-19T11:00:00Z","closure":{"reason":"subject_gone","cause":"agent_exited","episode":"e","by":"person","surface":"ios","at":"2026-11-19T11:00:00Z"}}
        ]}}]}
        """#
        struct Hosts: Decodable { let hosts: [HostHistory] }
        let section = try JSONDecoder().decode(Hosts.self, from: Data(json.utf8)).hosts[0]
        XCTAssertEqual(section.history.undecoded, 0)
        let past = section.history.items.map { PastDecision(item: $0, host: "here", hostIsLocal: true) }
        XCTAssertEqual(past.map(\.outcome), ["Closed by tend", "Closed"])
        XCTAssertEqual(past[0].text, "Closed by tend: the original request is gone")
        XCTAssertEqual(past[1].text, "Closed, asker gone: Agent exited")
        XCTAssertNotNil(past[0].at)
    }

    private static let foldedQueue = #"{"hosts":[{"alias":"here","local":true,"control":true,"subject_check":true,"close_unanswerable":true,"queue":{"items":[\#(question("gone_a", unanswerable: #"{"cause":"pane_gone","episode":"ep_a","since":"2026-11-16T00:00:00Z"}"#)),\#(question("gone_b", unanswerable: #"{"cause":"ended","episode":"ep_b","since":"2026-11-16T00:00:00Z"}"#))],"unanswerable_count":2}}]}"#
    private static let emptyQueue = #"{"hosts":[{"alias":"here","local":true,"control":true,"subject_check":true,"close_unanswerable":true,"queue":{"items":[]}}]}"#

    private func eventually(_ timeout: TimeInterval = 5, _ condition: () -> Bool) async {
        let end = Date().addingTimeInterval(timeout)
        while !condition(), Date() < end {
            try? await Task.sleep(nanoseconds: 50_000_000)
        }
    }

    /// Close all's report outlives the refresh that empties the group; it
    /// belongs to its pairing (forgetting clears it, a new pairing starts
    /// without it); a 401 during a close unpairs and leaves nothing behind.
    func testTheCloseAllReportOutlivesAnEmptiedFoldButNotItsPairing() async throws {
        StubProtocol.on("/api/decisions",
                        .init(status: 200, body: Self.foldedQueue),
                        .init(status: 200, body: Self.emptyQueue),
                        .init(status: 200, body: Self.foldedQueue))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
        StubProtocol.on("/api/decisions/close-unanswerable",
                        .init(status: 200, body: #"{"closed":["gone_a"],"skipped":[{"request_id":"gone_b","reason":"no longer unanswerable"}]}"#),
                        .init(status: 401, body: #"{"error":"unknown device"}"#))
        let model = decideModel()
        await model.refresh()
        XCTAssertEqual(model.closable.first?.decisions.count, 2)
        try await model.closeAll(XCTUnwrap(model.closable.element(at: 0), "model.closable has no item 0"))
        // One closed, one skipped; the refresh left nothing folded.
        XCTAssertEqual(model.cantAnswerCount, 0)
        XCTAssertEqual(model.closeAllResult?.text, "Closed 1 question. Skipped 1: gone_b (no longer unanswerable)")

        // Forget and pair again: the new pairing starts clean.
        model.forgetLocally()
        XCTAssertNil(model.closeAllResult)
        StubProtocol.on("/auth/devices/request",
                        .init(status: 201, body: #"{"device_code":"d2","user_code":"PAIR-AGIN","expires_in":600,"interval":1}"#))
        StubProtocol.on("/auth/devices/token",
                        .init(status: 201, body: #"{"device":{"id":"dev_2","name":"phone"},"token":"tdv_2"}"#))
        model.startPairing(address: "https://tend.test", name: "phone")
        await eventually { model.pairing != nil }
        XCTAssertNotNil(model.pairing)
        await model.refresh()
        XCTAssertEqual(model.cantAnswerCount, 2, "a new fold on the new pairing")
        XCTAssertNil(model.closeAllResult, "the old pairing's report is gone")

        // The dashboard forgot this device mid-close: unpaired, no report.
        try await model.closeAll(XCTUnwrap(model.closable.element(at: 0), "model.closable has no item 0"))
        XCTAssertNil(model.pairing)
        XCTAssertNil(model.closeAllResult)
    }

    func testARefreshAskedForDuringAnotherReturnsAfterAFreshRead() async throws {
        // The first read is slow and still shows nothing folded; the one
        // asked for meanwhile must not return before its own round.
        StubProtocol.on("/api/decisions",
                        .init(status: 200, body: Self.emptyQueue, delay: 0.5),
                        .init(status: 200, body: Self.foldedQueue))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
        let model = decideModel()
        let first = Task { await model.refresh() }
        try? await Task.sleep(nanoseconds: 100_000_000)
        await model.refresh()
        XCTAssertEqual(model.cantAnswerCount, 2, "returned before the read it asked for")
        await first.value
    }

    func testARefreshThatStopsHandsItsRoundToACallerStillWaiting() async throws {
        // The old pairing's read is slow; meanwhile the device is paired
        // again and asks for a read. The old one stops on the new session,
        // and the new pairing's caller must read for itself, not return
        // with nothing read.
        StubProtocol.on("/api/decisions",
                        .init(status: 200, body: Self.foldedQueue, delay: 3.0),
                        .init(status: 200, body: Self.foldedQueue))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
        StubProtocol.on("/auth/devices/request",
                        .init(status: 201, body: #"{"device_code":"d2","user_code":"PAIR-AGIN","expires_in":600,"interval":1}"#))
        StubProtocol.on("/auth/devices/token",
                        .init(status: 201, body: #"{"device":{"id":"dev_2","name":"phone"},"token":"tdv_2"}"#))
        let model = decideModel()
        let old = Task { await model.refresh() }
        try? await Task.sleep(nanoseconds: 100_000_000)
        model.forgetLocally()
        model.startPairing(address: "https://tend.test", name: "phone")
        await eventually { model.pairing != nil }
        XCTAssertNotNil(model.pairing)
        let started = Date()
        await model.refresh()
        XCTAssertEqual(model.cantAnswerCount, 2, "the new pairing's caller returned with nothing read")
        XCTAssertGreaterThan(Date().timeIntervalSince(started), 0.5, "it did not wait for the old read to stop")
        await old.value
    }

    func testDismissClearsTheReport() async throws {
        StubProtocol.on("/api/decisions", .init(status: 200, body: Self.foldedQueue))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
        StubProtocol.on("/api/decisions/close-unanswerable", .init(status: 200, body: #"{"closed":[],"skipped":[{"request_id":"gone_a","reason":"kept"}]}"#))
        let model = decideModel()
        await model.refresh()
        try await model.closeAll(XCTUnwrap(model.closable.element(at: 0), "model.closable has no item 0"))
        XCTAssertEqual(model.closeAllResult?.text, "Closed 0 questions. Skipped 1: gone_a (kept)")
        XCTAssertEqual(model.cantAnswerCount, 2)
        model.dismissCloseAllResult()
        XCTAssertNil(model.closeAllResult)
    }

    /// Another Fleet host's questions are kept and closed on that host:
    /// each request names it, Close all is one per host, and a host that
    /// cannot take them says why (docs/proposals/FLEET_UNANSWERABLE.md).
    func testAnotherHostsQuestionsAreKeptAndClosedThere() async throws {
        func host(_ alias: String, _ flags: String, _ id: String) -> String {
            #"{"alias":"\#(alias)","local":false,"control":true,\#(flags)"queue":{"items":[\#(Self.question(id, unanswerable: #"{"cause":"pane_gone","episode":"ep_\#(id)","since":"2026-11-16T00:00:00Z"}"#))],"unanswerable_count":1}}"#
        }
        let queue = #"{"hosts":[{"alias":"here","local":true,"control":true,"subject_check":true,"close_unanswerable":true,"queue":{"items":[\#(Self.question("gone_a", unanswerable: #"{"cause":"ended","episode":"ep_a","since":"2026-11-16T00:00:00Z"}"#))],"unanswerable_count":1}},"#
            + host("mini", #""subject_check":true,"close_unanswerable":true,"#, "m1") + ","
            + host("mbp", #""subject_check":true,"close_unanswerable":false,"#, "b1") + ","
            + host("old", "", "o1") + "]}"
        StubProtocol.on("/api/decisions", .init(status: 200, body: queue))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
        StubProtocol.on("/api/decisions/keep", .init(status: 200, body: #"{"request_id":"b1","episode":"ep_b1"}"#))
        StubProtocol.on("/api/decisions/close-unanswerable", .init(status: 200, body: #"{"closed":["m1"],"skipped":[]}"#))
        let model = decideModel()
        await model.refresh()
        XCTAssertEqual(model.closable.map(\.host), ["here", "mini"], "the paired host first, one per host")
        XCTAssertEqual(model.closable.map { $0.decisions.map(\.title) }, [["gone_a?"], ["m1?"]])
        XCTAssertEqual(model.cantAnswerNotes.map(\.host), ["mbp", "old"])
        XCTAssertEqual(model.cantAnswerNotes.map(\.reason), [.closeOff, .upgrade])
        XCTAssertEqual(CantAnswerGroup.confirmTitle(try XCTUnwrap(model.closable.element(at: 1), "model.closable has no item 1")), "Close 1 question on mini?")

        let theirs = try XCTUnwrap(model.cantAnswer.first { $0.title == "b1?" })
        XCTAssertTrue(model.canKeep(theirs), "Close all off there; Keep still works")
        XCTAssertFalse(model.canKeep(try XCTUnwrap(model.cantAnswer.first { $0.title == "o1?" })))
        let kept = await model.keep(theirs)
        XCTAssertTrue(kept)
        let keepBody = try XCTUnwrap(StubProtocol.bodies["/api/decisions/keep"])
        XCTAssertEqual(try JSONSerialization.jsonObject(with: keepBody) as? [String: String], ["request_id": "b1", "episode": "ep_b1", "host": "mbp"])

        try await model.closeAll(XCTUnwrap(model.closable.element(at: 1), "model.closable has no item 1"))
        let closeBody = try XCTUnwrap(StubProtocol.bodies["/api/decisions/close-unanswerable"])
        let sent = try XCTUnwrap(JSONSerialization.jsonObject(with: closeBody) as? [String: Any])
        XCTAssertEqual(sent["host"] as? String, "mini")
        XCTAssertEqual(sent["items"] as? [[String: String]], [["request_id": "m1", "episode": "ep_m1"]])
        XCTAssertEqual(model.closeAllResult?.text, "mini: Closed 1 question.")
    }
}
