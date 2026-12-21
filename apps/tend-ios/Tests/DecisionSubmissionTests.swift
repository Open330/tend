import XCTest
@testable import Tend

/// A decision is never lost on a bad connection (`decision_submission_v1`,
/// crates/tend/src/dashboard/decision_submit.rs): every retry of one
/// decision is the same submission, a lost answer is retried and read back
/// as Recorded, one that never lands says Still pending and keeps the
/// draft, and a competing or stale decision gets the host's receipt.
@MainActor
final class DecisionSubmissionTests: XCTestCase {
    override class func setUp() {
        DashboardClient.testProtocolClasses = [StubProtocol.self]
    }

    override func setUp() {
        StubProtocol.reset()
        CredentialStore.clear()
        AppModel.decisionRetryDelays = [10_000_000, 10_000_000]
    }

    override func tearDown() {
        CredentialStore.clear()
    }

    private static let path = "/api/decisions/requests/r1"
    private static let device = #"{"device":{"id":"dev_1","name":"phone"},"scope":["decide"],"features":["decision_submission"]}"#
    private static let queue = #"{"hosts":[{"alias":"here","local":true,"control":true,"covers":[],"unavailable":[],"queue":{"items":[{"kind":"human_request","request_id":"r1","body":"Which region?","from_session_id":"s1","from_pane":"%1","created_at":"2026-11-29T10:00:00Z","generation":3}],"truncated":false,"unavailable":[]}}]}"#
    private static let recorded = #"{"request_id":"r1","status":"completed","receipt":{"state":"recorded","submission":"$SUBMISSION"}}"#

    private func model() async -> AppModel {
        let origin = try! ServerOrigin(parsing: "https://tend.test")
        CredentialStore.save(Pairing(origin: origin, device: PairedDevice(id: "dev_1", name: "phone"), token: "tdv_x"))
        StubProtocol.on("/api/device", .init(status: 200, body: Self.device))
        StubProtocol.on("/api/decisions", .init(status: 200, body: Self.queue))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
        let model = AppModel()
        await model.refreshDevice()
        await model.refresh()
        return model
    }

    private func sentBodies() -> [[String: Any]] {
        StubProtocol.lock.withLock { StubProtocol.sent }
            .filter { $0.path == Self.path }
            .compactMap { try? JSONSerialization.jsonObject(with: $0.body) as? [String: Any] }
    }

    func testALostAnswerAfterApplyIsRetriedUnderTheSameKeyAndReadsRecorded() async throws {
        let model = await model()
        let question = try XCTUnwrap(model.pending.first)
        // Applied on the host, then the connection died before the answer.
        StubProtocol.on(Self.path, .init(status: 200, body: "", drop: true), .init(status: 200, body: Self.recorded))
        let ok = await model.answer(question, text: "eu-west")
        XCTAssertTrue(ok)
        let bodies = sentBodies()
        XCTAssertEqual(bodies.count, 2, "one automatic retry")
        let key = try XCTUnwrap(bodies[0]["submission"] as? String)
        XCTAssertNotNil(UUID(uuidString: key))
        XCTAssertEqual(bodies[1]["submission"] as? String, key, "the same submission")
        XCTAssertEqual(bodies[0]["generation"] as? Int, 3, "the generation the person read")
        XCTAssertNil(model.failures[question.id])
        XCTAssertEqual(model.outcome, "Answered. Recorded.")
    }

    func testALostAnswerBeforeApplySaysStillPendingAndTheRetryReusesTheKey() async throws {
        let model = await model()
        let question = try XCTUnwrap(model.pending.first)
        StubProtocol.on(Self.path, .init(status: 0, body: "", drop: true), .init(status: 0, body: "", drop: true),
                        .init(status: 0, body: "", drop: true), .init(status: 200, body: Self.recorded))
        let first = await model.answer(question, text: "us-east")
        XCTAssertFalse(first, "not confirmed: the composer (and its draft) stays open")
        XCTAssertEqual(model.failures[question.id], DecisionReceipt.stillPending)
        XCTAssertEqual(sentBodies().count, 3)
        let again = await model.answer(question, text: "us-east")
        XCTAssertTrue(again)
        let keys = Set(sentBodies().compactMap { $0["submission"] as? String })
        XCTAssertEqual(keys.count, 1, "every try was the same submission")
    }

    func testAnEditedDraftIsANewSubmission() async throws {
        let model = await model()
        let question = try XCTUnwrap(model.pending.first)
        StubProtocol.on(Self.path, .init(status: 503, body: #"{"error":"relay down"}"#), .init(status: 503, body: #"{"error":"relay down"}"#),
                        .init(status: 503, body: #"{"error":"relay down"}"#), .init(status: 200, body: Self.recorded))
        _ = await model.answer(question, text: "first words")
        _ = await model.answer(question, text: "better words")
        let keys = sentBodies().compactMap { $0["submission"] as? String }
        XCTAssertEqual(Set(keys).count, 2)
    }

    func testACompetingAnswerShowsTheHostsReceiptAndIsNotRetried() async throws {
        let model = await model()
        let question = try XCTUnwrap(model.pending.first)
        StubProtocol.on(Self.path, .init(status: 409, body: #"{"error":"already terminal","receipt":{"state":"answered_elsewhere","outcome":"completed","answer":"ap-south","by":"web:ops@example.com"}}"#))
        let ok = await model.answer(question, text: "eu-west")
        XCTAssertFalse(ok)
        XCTAssertEqual(sentBodies().count, 1, "a receipt is final")
        XCTAssertEqual(model.failures[question.id], "Answered elsewhere: ap-south (web:ops@example.com)")
    }

    func testAStaleGenerationSaysItChanged() async throws {
        let model = await model()
        let question = try XCTUnwrap(model.pending.first)
        StubProtocol.on(Self.path, .init(status: 409, body: #"{"error":"changed","receipt":{"state":"changed","generation":4}}"#))
        let ok = await model.answer(question, text: "eu-west")
        XCTAssertFalse(ok)
        XCTAssertEqual(model.failures[question.id], "This changed since you opened it. Read it again; your draft is kept.")
    }

    func testAKeyedAnswerWithoutItsReceiptIsNotRecorded() async throws {
        let model = await model()
        let question = try XCTUnwrap(model.pending.first)
        // An empty 200 (a proxy), a receipt for another key, a 202.
        StubProtocol.on(Self.path, .init(status: 200, body: "{}"),
                        .init(status: 200, body: #"{"receipt":{"state":"recorded","submission":"other"}}"#),
                        .init(status: 202, body: #"{"receipt":{"state":"pending"}}"#),
                        .init(status: 200, body: Self.recorded))
        let first = await model.answer(question, text: "eu-west")
        XCTAssertFalse(first)
        XCTAssertEqual(model.failures[question.id], DecisionReceipt.stillPending)
        let again = await model.answer(question, text: "eu-west")
        XCTAssertTrue(again)
        XCTAssertEqual(Set(sentBodies().compactMap { $0["submission"] as? String }).count, 1, "one key throughout")
    }

    // MARK: Approval cards

    private static let operate = device.replacingOccurrences(of: #""decide""#, with: #""operate""#)
    /// An approval card on another host that takes the owner's verified
    /// decision, read by a dashboard that signs this device's approvals.
    private static let remoteApproval = #"{"remote_approvals":true,"hosts":[{"alias":"mini","node_id":"n-mini","local":false,"control":true,"owner_approvals":true,"covers":[],"unavailable":[],"queue":{"items":[{"kind":"human_request","request_id":"r1","action":"approval","body":"Deploy to staging?","from_session_id":"s1","from_pane":"%1","created_at":"2026-12-21T10:00:00Z","generation":2}],"truncated":false,"unavailable":[]}}]}"#

    private func model(device: String, queue: String, scope: DeviceScope) async -> AppModel {
        let origin = try! ServerOrigin(parsing: "https://tend.test")
        CredentialStore.save(Pairing(origin: origin, device: PairedDevice(id: "dev_1", name: "phone"), token: "tdv_x", scope: scope))
        StubProtocol.on("/api/device", .init(status: 200, body: device))
        StubProtocol.on("/api/device/fleet", .init(status: 200, body: #"{"hosts":[]}"#))
        StubProtocol.on("/api/decisions", .init(status: 200, body: queue))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
        let model = AppModel()
        await model.refreshDevice()
        await model.refresh()
        return model
    }

    func testAnApprovalOnAnotherHostIsSentAsAnExplicitKeyedApproval() async throws {
        let model = await model(device: Self.operate, queue: Self.remoteApproval, scope: .operate)
        let card = try XCTUnwrap(model.pending.first)
        XCTAssertTrue(card.isApproval)
        XCTAssertTrue(model.approves(card))
        StubProtocol.on(Self.path, .init(status: 200, body: Self.recorded))
        let ok = await model.answer(card, text: "", approved: true)
        XCTAssertTrue(ok)
        let body = try XCTUnwrap(sentBodies().first)
        XCTAssertEqual(body["approval"] as? String, "approved")
        XCTAssertEqual(body["answer"] as? String, "", "an empty note: tendd records Approved.")
        XCTAssertEqual(body["declined"] as? Bool, false)
        XCTAssertEqual(body["host"] as? String, "mini")
        XCTAssertEqual(body["generation"] as? Int, 2)
        XCTAssertNotNil((body["submission"] as? String).flatMap(UUID.init(uuidString:)))
        XCTAssertEqual(model.outcome, "Approved. Recorded.")
    }

    func testAnApprovalCardIsNeverAnsweredWithText() async throws {
        let model = await model(device: Self.operate, queue: Self.remoteApproval, scope: .operate)
        let card = try XCTUnwrap(model.pending.first)
        let ok = await model.answer(card, text: "yes")
        XCTAssertFalse(ok)
        XCTAssertTrue(sentBodies().isEmpty, "a typed answer is not an approval")
    }

    func testDecliningAnApprovalSaysSoExplicitly() async throws {
        let model = await model(device: Self.operate, queue: Self.remoteApproval, scope: .operate)
        let card = try XCTUnwrap(model.pending.first)
        StubProtocol.on(Self.path, .init(status: 200, body: Self.recorded))
        let ok = await model.answer(card, text: "not today", declined: true)
        XCTAssertTrue(ok)
        let body = try XCTUnwrap(sentBodies().first)
        XCTAssertEqual(body["declined"] as? Bool, true)
        XCTAssertEqual(body["approval"] as? String, "declined")
        XCTAssertEqual(body["answer"] as? String, "not today")
        XCTAssertEqual(model.outcome, "Declined. Recorded.")
    }

    func testAnotherHostsApprovalIsDecidedThereUnlessBothSidesTakeIt() async throws {
        for queue in [
            Self.remoteApproval.replacingOccurrences(of: #""owner_approvals":true,"#, with: ""),
            Self.remoteApproval.replacingOccurrences(of: #""remote_approvals":true,"#, with: ""),
        ] {
            StubProtocol.reset()
            let model = await model(device: Self.operate, queue: queue, scope: .operate)
            let card = try XCTUnwrap(model.pending.first)
            XCTAssertTrue(card.decidable)
            XCTAssertFalse(model.approves(card))
            let ok = await model.answer(card, text: "", approved: true)
            XCTAssertFalse(ok)
            XCTAssertTrue(sentBodies().isEmpty)
        }
    }

    func testALocalApprovalIsApprovedFromADecidingDevice() async throws {
        let queue = Self.queue.replacingOccurrences(of: #""kind":"human_request","#, with: #""kind":"human_request","action":"approval","#)
        let model = await model(device: Self.device, queue: queue, scope: .decide)
        let card = try XCTUnwrap(model.pending.first)
        XCTAssertTrue(model.approves(card))
        StubProtocol.on(Self.path, .init(status: 200, body: Self.recorded))
        let ok = await model.answer(card, text: "ship it", approved: true)
        XCTAssertTrue(ok)
        let body = try XCTUnwrap(sentBodies().first)
        XCTAssertEqual(body["approval"] as? String, "approved")
        XCTAssertNil(body["host"])
        XCTAssertEqual(body["generation"] as? Int, 3)
    }

    func testAnOrdinaryQuestionCarriesNoApproval() async throws {
        let model = await model()
        let question = try XCTUnwrap(model.pending.first)
        XCTAssertFalse(question.isApproval)
        let refused = await model.answer(question, text: "eu-west", approved: true)
        XCTAssertFalse(refused, "only an approval card is approved")
        StubProtocol.on(Self.path, .init(status: 200, body: Self.recorded))
        let ok = await model.answer(question, text: "eu-west")
        XCTAssertTrue(ok)
        XCTAssertNil(try XCTUnwrap(sentBodies().first)["approval"])
    }

    func testAnOlderDashboardGetsNeitherField() async throws {
        let origin = try! ServerOrigin(parsing: "https://tend.test")
        CredentialStore.save(Pairing(origin: origin, device: PairedDevice(id: "dev_1", name: "phone"), token: "tdv_x"))
        StubProtocol.on("/api/device", .init(status: 200, body: #"{"device":{"id":"dev_1","name":"phone"},"scope":["decide"]}"#))
        StubProtocol.on("/api/decisions", .init(status: 200, body: Self.queue))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
        StubProtocol.on(Self.path, .init(status: 200, body: #"{"request_id":"r1","status":"completed"}"#))
        let model = AppModel()
        await model.refreshDevice()
        await model.refresh()
        let ok = await model.answer(try XCTUnwrap(model.pending.first), text: "eu-west")
        XCTAssertTrue(ok)
        let body = try XCTUnwrap(sentBodies().first)
        XCTAssertNil(body["submission"])
        XCTAssertNil(body["generation"])
        XCTAssertEqual(model.outcome, "Answered.")
    }
}
