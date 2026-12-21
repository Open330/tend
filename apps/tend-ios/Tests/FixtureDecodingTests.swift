import XCTest
@testable import Tend

/// The shared models decode what a real tendd sent (apps/shared/Fixtures).
final class FixtureDecodingTests: XCTestCase {
    private func fixture(_ name: String) throws -> Data {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: name, withExtension: "json"), name)
        return try Data(contentsOf: url)
    }

    private struct Hosts<T: Decodable>: Decodable { let hosts: [T] }

    func testQueueFromARealDaemon() throws {
        let hosts = try JSONDecoder().decode(Hosts<HostQueue>.self, from: fixture("decisions")).hosts
        XCTAssertEqual(hosts.count, 1)
        let local = hosts[0]
        XCTAssertTrue(local.local)
        XCTAssertTrue(local.queue.isComplete)
        let decisions = PendingDecision.from(local)
        XCTAssertEqual(decisions.count, 3)
        XCTAssertTrue(decisions.allSatisfy(\.decidable))
        let question = try XCTUnwrap(decisions.first(where: \.isQuestion))
        XCTAssertTrue(question.title.hasPrefix("Ship the storage migration"))
        XCTAssertNotNil(question.since)
        let result = try XCTUnwrap(decisions.first(where: { !$0.isQuestion }))
        XCTAssertEqual(result.title, "Merge the retry path now?")
        XCTAssertEqual(result.options, ["merge now", "wait for the perf run"])
        XCTAssertEqual(result.recommendation, "merge now: the perf run only covers reads")
        XCTAssertEqual(result.evidence.count, 2)
        XCTAssertTrue(result.detail?.hasPrefix("Retry path") == true)
    }

    func testFleetSectionsUnknownKindsAndHostsThatCannotDecide() throws {
        let hosts = try JSONDecoder().decode(Hosts<HostQueue>.self, from: fixture("decisions-fleet")).hosts
        XCTAssertEqual(hosts.map(\.alias).count, 3)
        // An item kind this app does not know is counted, not fatal.
        XCTAssertEqual(hosts[0].queue.undecoded, 1)
        XCTAssertFalse(hosts[0].queue.isComplete)
        XCTAssertEqual(PendingDecision.from(hosts[0]).count, 3)
        // An offline host says why it is empty.
        XCTAssertEqual(hosts[1].unavailable, ["decision queue: host is offline"])
        // An observe-only host's waiting agent is shown, not decided here.
        let waiting = try XCTUnwrap(PendingDecision.from(hosts[2]).first)
        XCTAssertFalse(waiting.decidable)
        XCTAssertEqual(waiting.title, "Allow shell command?")
    }

    func testHistoryFromARealDaemon() throws {
        let hosts = try JSONDecoder().decode(Hosts<HostHistory>.self, from: fixture("decisions-history")).hosts
        let items = hosts.flatMap { section in section.history.items.map { PastDecision(item: $0, host: section.alias) } }
        XCTAssertEqual(items.count, 4)
        XCTAssertEqual(hosts[0].history.undecoded, 0)
        XCTAssertTrue(items.contains { $0.outcome == "Answered" && $0.text == "Yes, behind the flag" })
        let accepted = try XCTUnwrap(items.first { $0.outcome == "Accepted" })
        XCTAssertTrue(accepted.by?.hasPrefix("app:UI test") == true)
        XCTAssertNotNil(accepted.at)
        XCTAssertTrue(items.allSatisfy { $0.verifiedBy == nil })
    }

    /// The owner's paired device decided it, as the host verified
    /// (`verified_by`): shown on the decided card; a stamp naming nobody
    /// shows nothing and never hides the entry.
    func testAVerifiedOwnerDecisionNamesTheDeviceAndHub() throws {
        let json = #"""
        {"items":[
          {"kind":"human_answer","request_id":"rq_v","body":"Deploy?","action":"approval","from_session_id":"s","from_pane":"%1",
           "created_at":"2026-12-21T01:00:00Z","status":"completed","answer":"Approved.","answered_at":"2026-12-21T02:00:00Z",
           "verified_by":{"device":"app:Muse#1a2b3c4d","hub":"jiun-mini","hub_node_id":"6f1c0e9a-0000-4000-8000-000000000001"}},
          {"kind":"human_answer","request_id":"rq_x","body":"Ship?","from_session_id":"s","from_pane":"%1",
           "created_at":"2026-12-21T01:00:00Z","status":"completed","answer":"Yes","answered_at":"2026-12-21T02:00:00Z",
           "verified_by":{"hub":"jiun-mini"}}
        ]}
        """#
        let history = try JSONDecoder().decode(TendDecisionHistory.self, from: Data(json.utf8))
        XCTAssertEqual(history.undecoded, 0)
        let items = history.items.map { PastDecision(item: $0, host: "mini") }
        XCTAssertEqual(items[0].verifiedBy?.text, "Verified: owner via app:Muse#1a2b3c4d (hub jiun-mini)")
        XCTAssertEqual(items[0].verifiedBy?.hubNodeID, "6f1c0e9a-0000-4000-8000-000000000001")
        XCTAssertNil(items[1].verifiedBy)
    }
}
