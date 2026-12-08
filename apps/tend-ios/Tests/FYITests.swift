import XCTest
@testable import Tend

/// FYI (C1-A) on the phone: what an asker declared only tells sits below
/// Your turn, outside its number and every badge, on the board and on a
/// decide-only device's queue; Seen sends `POST /api/decisions/seen` with
/// the request and, for another Fleet host, its alias; a refusal is said
/// on the row, which stays.
@MainActor
final class FYITests: XCTestCase {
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

    private static func question(_ id: String, host: String = "here", attention: String? = "decide") -> String {
        let told = attention.map { #","attention":"\#($0)""# } ?? ""
        return #"{"kind":"human_request","request_id":"\#(id)","body":"\#(id)?","from_session_id":"s_\#(id)","from_pane":"%1","created_at":"2026-11-10T10:00:00Z","host":"\#(host)","actionable":true\#(told)}"#
    }

    /// Your turn with one decision; FYI with `fyi` (each a request id and
    /// its host).
    private static func board(fyi: [(String, String)]) -> String {
        let told = fyi.map { question($0.0, host: $0.1, attention: "fyi") }.joined(separator: ",")
        let lanes = #"{"needs_you":{"groups":[{"items":[\#(question("ask"))]}]},"fyi":{"count":\#(fyi.count),"groups":[{"items":[\#(told)]}]}}"#
        let hosts = #"[{"alias":"here","local":true,"control":true},{"alias":"far","control":true}]"#
        return #"{"hosts":[{"alias":"here","local":true},{"alias":"far"}],"decision_hosts":\#(hosts),"lanes":\#(lanes),"counts":{"your_turn":1,"actionable":1,"fyi":\#(fyi.count),"coverage":"complete"}}"#
    }

    private static let homeDevice = #"{"device":{"id":"dev_1","name":"phone"},"scope":["operate"],"features":["home"]}"#
    private static let fleetJSON = #"{"hosts":[{"alias":"here","local":true,"state":"online","remote":{"agents":[]}}]}"#
    private static let seenOutcome = #"{"request_id":"told","seen":{"at":"2026-11-30T00:00:00Z","surface":"ios"},"replay":false}"#

    private func operateModel() async -> AppModel {
        StubProtocol.on("/api/device", .init(status: 200, body: Self.homeDevice))
        StubProtocol.on("/api/device/fleet", .init(status: 200, body: Self.fleetJSON))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
        let origin = try! ServerOrigin(parsing: "https://tend.test")
        CredentialStore.save(Pairing(origin: origin, device: PairedDevice(id: "dev_1", name: "phone"), token: "tdv_x", scope: .operate))
        let model = AppModel()
        await model.refreshDevice()
        return model
    }

    private func sent(_ path: String) throws -> [String: String] {
        let body = try XCTUnwrap(StubProtocol.bodies[path])
        return try XCTUnwrap(JSONSerialization.jsonObject(with: body) as? [String: String])
    }

    func testTheBadgeIsYourTurnAloneAndSeenClearsTheRow() async throws {
        StubProtocol.on("/api/device/home",
                        .init(status: 200, body: Self.board(fyi: [("told", "here"), ("far_told", "far")])),
                        .init(status: 200, body: Self.board(fyi: [("far_told", "far")])))
        StubProtocol.on("/api/decisions/seen", .init(status: 200, body: Self.seenOutcome))
        let model = await operateModel()
        await model.refresh()
        XCTAssertEqual(model.pending.compactMap(\.requestID), ["ask"])
        XCTAssertEqual(model.badgeCount, 1, "FYI is never on the badge")
        XCTAssertEqual(model.count(.yourTurn), 1)
        XCTAssertFalse(model.yourTurnMayBeMore)
        XCTAssertEqual(model.fyi.compactMap(\.requestID), ["told", "far_told"])
        XCTAssertEqual(model.fyiCount, 2)

        let told = try XCTUnwrap(model.fyi.element(at: 0), "model.fyi has no item 0")
        let done = await model.seen(told)
        XCTAssertTrue(done)
        // This host's own: no host field.
        XCTAssertEqual(try sent("/api/decisions/seen"), ["request_id": "told"])
        XCTAssertEqual(model.fyi.compactMap(\.requestID), ["far_told"])
        XCTAssertEqual(model.fyiCount, 1)
        XCTAssertEqual(model.badgeCount, 1)
        XCTAssertNil(model.failures[told.id])
        XCTAssertTrue(model.seenHeld.isEmpty, "the read no longer lists it: nothing is held")

        // Another Fleet host's FYI names that host.
        _ = try await model.seen(XCTUnwrap(model.fyi.element(at: 0), "model.fyi has no item 0"))
        XCTAssertEqual(try sent("/api/decisions/seen"), ["request_id": "far_told", "host": "far"])
    }

    /// Seen confirmed, then a read that fails or still lists it: the row
    /// stays gone, the count without it.
    func testASeenRowNeverComesBackOnAStaleRead() async throws {
        let listed = Self.board(fyi: [("told", "here")])
        StubProtocol.on("/api/device/home", .init(status: 200, body: listed), .init(status: 200, body: listed), .init(status: 500, body: #"{"error":"down"}"#))
        StubProtocol.on("/api/decisions/seen", .init(status: 200, body: Self.seenOutcome))
        let model = await operateModel()
        await model.refresh()
        let done = try await model.seen(XCTUnwrap(model.fyi.element(at: 0), "model.fyi has no item 0"))
        XCTAssertTrue(done)
        XCTAssertTrue(model.fyi.isEmpty)
        XCTAssertEqual(model.fyiCount, 0)
        await model.refresh()
        XCTAssertTrue(model.fyi.isEmpty)
    }

    /// A refusal (409: it is a decision now, or already answered; 403: a
    /// host that cannot take it) is said on the row, which stays.
    func testARefusalIsSaidOnTheRow() async throws {
        StubProtocol.on("/api/device/home", .init(status: 200, body: Self.board(fyi: [("far_told", "far")])))
        StubProtocol.on("/api/decisions/seen", .init(status: 403, body: #"{"error":"far is observe-only: mark it seen there"}"#))
        let model = await operateModel()
        await model.refresh()
        let told = try XCTUnwrap(model.fyi.first)
        let done = await model.seen(told)
        XCTAssertFalse(done)
        XCTAssertEqual(model.failures[told.id], "far is observe-only: mark it seen there")
        XCTAssertEqual(model.fyi.compactMap(\.requestID), ["far_told"])
        XCTAssertEqual(model.pairing?.token, "tdv_x", "a 403 is not a sign-out")
        // A decision is never sent as Seen.
        let ask = try XCTUnwrap(model.pending.first)
        StubProtocol.reset()
        let sentDecision = await model.seen(ask)
        XCTAssertFalse(sentDecision)
        XCTAssertFalse(StubProtocol.seen.contains("/api/decisions/seen"))
    }

    /// A decide-only device reads the queue: a question whose `attention`
    /// is "fyi" goes to FYI; absent (an older tendd) is a decision; only
    /// FYIs left is all clear.
    func testTheQueueSplitsFYIForADeviceThatOnlyDecides() async throws {
        let items = [
            Self.question("ask", attention: nil),
            Self.question("told", attention: "fyi"),
            Self.question("plain", attention: "decide"),
        ].joined(separator: ",")
        let queue = #"{"hosts":[{"alias":"here","local":true,"control":true,"queue":{"items":[\#(items)]}}]}"#
        StubProtocol.on("/api/decisions", .init(status: 200, body: queue))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
        StubProtocol.on("/api/decisions/seen", .init(status: 200, body: Self.seenOutcome))
        let origin = try! ServerOrigin(parsing: "https://tend.test")
        CredentialStore.save(Pairing(origin: origin, device: PairedDevice(id: "dev_1", name: "phone"), token: "tdv_x"))
        let model = AppModel()
        await model.refresh()
        XCTAssertEqual(model.pending.compactMap(\.requestID), ["ask", "plain"])
        XCTAssertEqual(model.badgeCount, 2)
        XCTAssertEqual(model.fyi.compactMap(\.requestID), ["told"])
        XCTAssertEqual(model.fyiCount, 1)
        let done = try await model.seen(XCTUnwrap(model.fyi.element(at: 0), "model.fyi has no item 0"))
        XCTAssertTrue(done)
        XCTAssertEqual(try sent("/api/decisions/seen"), ["request_id": "told"])

        struct Hosts: Decodable { let hosts: [HostQueue] }
        let onlyTold = #"{"hosts":[{"alias":"here","local":true,"control":true,"queue":{"items":[\#(Self.question("told", attention: "fyi"))]}}]}"#
        XCTAssertTrue(AppModel.allClear(try JSONDecoder().decode(Hosts.self, from: Data(onlyTold.utf8)).hosts))
    }
}
