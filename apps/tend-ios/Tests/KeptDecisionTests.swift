import XCTest
@testable import Tend

/// A decision kept across a relaunch (C3-C, `decision_submission_check_v1`):
/// saved before it is sent; after a kill mid-submit the next launch asks
/// the host what became of its key — never sending it again on its own —
/// and says Recorded earlier or Still pending with Send again. A changed
/// item gives the draft back for a new decision; another pairing never
/// sees what was kept; sign-out clears it.
@MainActor
final class KeptDecisionTests: XCTestCase {
    private var directory: URL!

    override class func setUp() {
        DashboardClient.testProtocolClasses = [StubProtocol.self]
    }

    override func setUp() {
        StubProtocol.reset()
        CredentialStore.clear()
        AppModel.decisionRetryDelays = [10_000_000, 10_000_000]
        directory = FileManager.default.temporaryDirectory.appendingPathComponent("kept-\(UUID().uuidString)")
        KeptDecisionStore.directoryOverride = directory
    }

    override func tearDown() {
        CredentialStore.clear()
        try? FileManager.default.removeItem(at: directory)
        KeptDecisionStore.directoryOverride = nil
    }

    private static let path = "/api/decisions/requests/r1"
    private static let check = "/api/decisions/submissions"
    private static let card = "here/q/r1"
    private static let device = #"{"device":{"id":"dev_1","name":"phone"},"scope":["decide"],"features":["decision_submission","decision_submission_check"]}"#
    private static let queue = #"{"hosts":[{"alias":"here","local":true,"control":true,"covers":[],"unavailable":[],"queue":{"items":[{"kind":"human_request","request_id":"r1","body":"Which region?","from_session_id":"s1","from_pane":"%1","created_at":"2026-11-29T10:00:00Z","generation":3}],"truncated":false,"unavailable":[]}}]}"#
    private static let recorded = #"{"request_id":"r1","status":"completed","receipt":{"state":"recorded","submission":"$SUBMISSION"}}"#
    private static let drop = StubProtocol.Reply(status: 0, body: "", drop: true)

    private func pair(
        device id: String = "dev_1",
        features: String = KeptDecisionTests.device,
        scope: DeviceScope = .decide,
        queue: String = KeptDecisionTests.queue
    ) {
        let origin = try! ServerOrigin(parsing: "https://tend.test")
        CredentialStore.save(Pairing(origin: origin, device: PairedDevice(id: id, name: "phone"), token: "tdv_x", scope: scope))
        StubProtocol.on("/api/device", .init(status: 200, body: features))
        StubProtocol.on("/api/decisions", .init(status: 200, body: queue))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: #"{"hosts":[]}"#))
    }

    /// A launch: a new model over what the last one left.
    private func launch() async -> AppModel {
        let model = AppModel()
        await model.refreshDevice()
        await model.refresh()
        return model
    }

    private func bodies(_ path: String) -> [[String: Any]] {
        StubProtocol.lock.withLock { StubProtocol.sent }
            .filter { $0.path == path }
            .compactMap { try? JSONSerialization.jsonObject(with: $0.body) as? [String: Any] }
    }

    private var storedScope: String {
        let origin = try! ServerOrigin(parsing: "https://tend.test")
        return KeptDecisionStore.scope(Pairing(origin: origin, device: PairedDevice(id: "dev_1", name: "phone"), token: "tdv_x"))
    }

    /// An answer whose every try was lost: the app is killed right after.
    private func killedMidSubmit(_ text: String = "eu-west") async throws -> String {
        pair()
        let model = await launch()
        let question = try XCTUnwrap(model.pending.first)
        StubProtocol.on(Self.path, Self.drop, Self.drop, Self.drop)
        let ok = await model.answer(question, text: text)
        XCTAssertFalse(ok)
        let kept = KeptDecisionStore.load(scope: storedScope)
        XCTAssertEqual(kept.count, 1, "kept while unconfirmed")
        let key = try XCTUnwrap(bodies(Self.path).first?["submission"] as? String)
        XCTAssertEqual(kept.first?.submission, key)
        XCTAssertEqual(kept.first?.generation, 3)
        XCTAssertEqual(kept.first?.draft, text)
        StubProtocol.reset()
        return key
    }

    func testRemoteReviewRelaunchKeepsOfflineDraftAndReadsReceiptOffHome() async throws {
        let remoteQueue = #"{"hosts":[{"alias":"owner","local":false,"control":true,"decides_reviews":true,"queue":{"items":[{"kind":"review","id":"rev_1","summary":"Check the patch","generation":4,"target":{"kind":"session","session_id":"s1"},"requested_by":{"kind":"agent"}}],"truncated":false,"unavailable":[]}}]}"#
        let path = "/api/decisions/reviews/rev_1"
        pair(queue: remoteQueue)
        StubProtocol.on(path, Self.drop, Self.drop, Self.drop)
        let first = await launch()
        let review = try XCTUnwrap(first.pending.first)
        let confirmed = await first.review(review, .returned, note: "Keep this note")
        XCTAssertFalse(confirmed)
        let key = try XCTUnwrap(bodies(path).first?["submission"] as? String)
        XCTAssertEqual(Set(bodies(path).compactMap { $0["submission"] as? String }), [key])

        StubProtocol.reset()
        pair(queue: #"{"hosts":[]}"#)
        StubProtocol.on(Self.check, .init(status: 200, body: #"{"receipt":{"state":"unknown"}}"#))
        let offline = await launch()
        XCTAssertEqual(offline.keptNotices.first?.kept.draft, "Keep this note")
        XCTAssertEqual(KeptDecisionStore.load(scope: storedScope).first?.submission, key)
        XCTAssertEqual(bodies(path).count, 0)

        StubProtocol.reset()
        pair(queue: #"{"hosts":[]}"#)
        StubProtocol.on(Self.check, .init(status: 200, body: """
        {"receipt":{"state":"recorded","submission":"\(key)"}}
        """))
        let reopened = await launch()
        XCTAssertTrue(reopened.pending.isEmpty)
        XCTAssertTrue(reopened.keptNotices.first?.ok == true)
        XCTAssertEqual(bodies(Self.check).first?["host"] as? String, "owner")
        XCTAssertEqual(bodies(Self.check).first?["generation"] as? Int, 4)
        XCTAssertEqual(bodies(path).count, 0)
        XCTAssertTrue(KeptDecisionStore.load(scope: storedScope).isEmpty)
    }

    func testRemoteStartChecksStatusBeforeRetryIsOfferedAgain() async throws {
        let operate = Self.device.replacingOccurrences(of: #""decide""#, with: #""operate""#)
        let queue = Self.queue
            .replacingOccurrences(of: #""local":true"#, with: #""local":false,"recovers_starts":true"#)
            .replacingOccurrences(of: "s1", with: PendingDecision.startFailedSession)
        pair(features: operate, scope: .operate, queue: queue)
        StubProtocol.on("/api/device/fleet", .init(status: 200, body: #"{"hosts":[]}"#))
        StubProtocol.on(Self.path, Self.drop)
        let model = await launch()
        let decision = try XCTUnwrap(model.pending.first)
        XCTAssertTrue(decision.isRemoteStart)
        let sent = await model.answer(decision, text: "Retry")
        XCTAssertFalse(sent)
        let notice = try XCTUnwrap(model.keptNotices.first)
        XCTAssertTrue(notice.recheck)
        XCTAssertFalse(notice.resend)
        let duplicate = await model.answer(decision, text: "Retry")
        XCTAssertFalse(duplicate)
        XCTAssertEqual(bodies(Self.path).count, 1)
        StubProtocol.on(Self.check, .init(status: 200, body: #"{"receipt":{"state":"pending","host":"here","generation":3}}"#))
        await model.recheckRecovery(notice)
        XCTAssertTrue(model.keptNotices.first?.resend == true)
        XCTAssertEqual(bodies(Self.path).count, 1, "checking never submits")
    }

    func testRemoteRetryReportsTheEarlierDiscardInsteadOfSuccess() async throws {
        let operate = Self.device.replacingOccurrences(of: #""decide""#, with: #""operate""#)
        let queue = Self.queue
            .replacingOccurrences(of: #""local":true"#, with: #""local":false,"recovers_starts":true"#)
            .replacingOccurrences(of: "s1", with: PendingDecision.startFailedSession)
        pair(features: operate, scope: .operate, queue: queue)
        StubProtocol.on("/api/device/fleet", .init(status: 200, body: #"{"hosts":[]}"#))
        StubProtocol.on(Self.path, Self.drop)
        let model = await launch()
        let decision = try XCTUnwrap(model.pending.first)
        _ = await model.answer(decision, text: "Retry")
        let notice = try XCTUnwrap(model.keptNotices.first)

        StubProtocol.on(Self.check, .init(status: 200, body: #"{"receipt":{"state":"recorded_earlier","host":"here","answer":"Discard"}}"#))
        await model.recheckRecovery(notice)

        let settled = try XCTUnwrap(model.keptNotices.first)
        XCTAssertEqual(settled.text, "Your earlier answer was recorded: Discard")
        XCTAssertFalse(settled.ok)
        XCTAssertFalse(settled.resend)
        XCTAssertTrue(model.recoveryNeedsCheck(decision.id))
        XCTAssertTrue(KeptDecisionStore.load(scope: storedScope).isEmpty)
        XCTAssertEqual(bodies(Self.path).count, 1)
    }

    func testKilledBeforeItLandedReadsStillPendingAndOnlyThePersonSendsItAgain() async throws {
        let key = try await killedMidSubmit()
        pair()
        StubProtocol.on(Self.check, .init(status: 200, body: #"{"receipt":{"state":"pending","generation":3}}"#))
        let model = await launch()
        XCTAssertEqual(bodies(Self.path).count, 0, "a relaunch never resends on its own")
        let check = try XCTUnwrap(bodies(Self.check).first)
        XCTAssertEqual(check["kind"] as? String, "request")
        XCTAssertEqual(check["id"] as? String, "r1")
        XCTAssertEqual(check["submission"] as? String, key)
        XCTAssertEqual(check["generation"] as? Int, 3)
        let notice = try XCTUnwrap(model.keptNotices.first)
        XCTAssertEqual(notice.text, "Still pending — send again")
        XCTAssertTrue(notice.resend)
        XCTAssertEqual(model.restoredDrafts[Self.card]?.draft, "eu-west", "the draft goes back to its card")

        StubProtocol.on(Self.path, .init(status: 200, body: Self.recorded))
        await model.sendKept(notice)
        XCTAssertEqual(bodies(Self.path).first?["submission"] as? String, key, "Send again is the same submission")
        XCTAssertEqual(model.keptNotices.first?.text, "Recorded.")
        XCTAssertTrue(KeptDecisionStore.load(scope: storedScope).isEmpty, "settled: nothing kept")
    }

    func testThePendingCardsOwnSendReusesTheKey() async throws {
        let key = try await killedMidSubmit()
        pair()
        StubProtocol.on(Self.check, .init(status: 200, body: #"{"receipt":{"state":"pending","generation":3}}"#))
        let model = await launch()
        StubProtocol.on(Self.path, .init(status: 200, body: Self.recorded))
        let ok = await model.answer(try XCTUnwrap(model.pending.first), text: "eu-west")
        XCTAssertTrue(ok)
        XCTAssertEqual(bodies(Self.path).first?["submission"] as? String, key)
        XCTAssertTrue(KeptDecisionStore.load(scope: storedScope).isEmpty)
    }

    func testKilledAfterItLandedReadsRecordedEarlierWithoutSending() async throws {
        let key = try await killedMidSubmit()
        pair()
        StubProtocol.on(Self.check, .init(status: 200, body: #"{"receipt":{"state":"recorded","submission":"\#(key)"}}"#))
        let model = await launch()
        XCTAssertEqual(bodies(Self.path).count, 0)
        XCTAssertEqual(model.keptNotices.first?.text, "Recorded earlier")
        XCTAssertEqual(model.keptNotices.first?.resend, false)
        XCTAssertNil(model.restoredDrafts[Self.card])
        XCTAssertTrue(KeptDecisionStore.load(scope: storedScope).isEmpty)
        // A second launch has nothing left to check.
        StubProtocol.reset()
        pair()
        _ = await launch()
        XCTAssertEqual(bodies(Self.check).count, 0)
    }

    func testAChangedItemGivesTheDraftBackForANewDecision() async throws {
        let key = try await killedMidSubmit("us-east")
        pair()
        StubProtocol.on(Self.check, .init(status: 200, body: #"{"receipt":{"state":"changed","generation":4}}"#))
        let model = await launch()
        XCTAssertEqual(model.keptNotices.first?.text, "Changed since you wrote this — read it, then send again")
        XCTAssertEqual(model.keptNotices.first?.resend, false, "never the old submission again")
        XCTAssertEqual(model.takeRestoredDraft(Self.card)?.draft, "us-east")
        XCTAssertNil(model.restoredDrafts[Self.card], "taken once")
        XCTAssertTrue(KeptDecisionStore.load(scope: storedScope).isEmpty)
        // Sent again from the card: a new decision under a new key.
        StubProtocol.on(Self.path, .init(status: 200, body: Self.recorded))
        _ = await model.answer(try XCTUnwrap(model.pending.first), text: "us-east")
        XCTAssertNotEqual(bodies(Self.path).first?["submission"] as? String, key)
    }

    func testChangedAccessKeepsItUnconfirmedAndAnotherPairingNeverSeesIt() async throws {
        _ = try await killedMidSubmit()
        // The host refuses the check (a narrowed relay, a proxy): kept,
        // said honestly, and still only sent by a press.
        pair()
        StubProtocol.on(Self.check, .init(status: 403, body: #"{"error":"that request is not addressed to you"}"#))
        let model = await launch()
        XCTAssertEqual(bodies(Self.path).count, 0)
        XCTAssertEqual(model.keptNotices.first?.text, "Couldn't confirm — send again if it's still needed")
        XCTAssertEqual(KeptDecisionStore.load(scope: storedScope).count, 1)

        // Paired again as another device: dropped unread.
        StubProtocol.reset()
        CredentialStore.clear()
        pair(device: "dev_2")
        let other = await launch()
        XCTAssertTrue(other.keptNotices.isEmpty)
        XCTAssertEqual(bodies(Self.check).count, 0)
        XCTAssertTrue(KeptDecisionStore.load(scope: storedScope).isEmpty)
    }

    func testSignOutClearsWhatWasKept() async throws {
        _ = try await killedMidSubmit()
        pair()
        StubProtocol.on(Self.check, .init(status: 200, body: #"{"receipt":{"state":"pending","generation":3}}"#))
        let model = await launch()
        XCTAssertEqual(model.keptNotices.count, 1)
        model.forgetLocally()
        XCTAssertTrue(model.keptNotices.isEmpty)
        XCTAssertNil(model.restoredDrafts[Self.card])
        XCTAssertTrue(KeptDecisionStore.load(scope: storedScope).isEmpty)
    }

    func testAnOlderDashboardIsNotAskedAndSaysItCouldNotConfirm() async throws {
        _ = try await killedMidSubmit()
        pair(features: #"{"device":{"id":"dev_1","name":"phone"},"scope":["decide"],"features":["decision_submission"]}"#)
        let model = await launch()
        XCTAssertEqual(bodies(Self.check).count, 0)
        XCTAssertEqual(bodies(Self.path).count, 0)
        XCTAssertEqual(model.keptNotices.first?.resend, true)
    }

    func testARecoveredNoticeIsRetiredByAnEditedCardSubmissionAndCannotClearIt() async throws {
        let oldKey = try await killedMidSubmit()
        pair()
        StubProtocol.on(Self.check, .init(status: 200, body: #"{"receipt":{"state":"pending","generation":3}}"#))
        let model = await launch()
        let stale = try XCTUnwrap(model.keptNotices.first)
        // Edited on the card, and lost again.
        StubProtocol.on(Self.path, Self.drop, Self.drop, Self.drop)
        let ok = await model.answer(try XCTUnwrap(model.pending.first), text: "eu-west, edited")
        XCTAssertFalse(ok)
        let newKey = try XCTUnwrap(bodies(Self.path).last?["submission"] as? String)
        XCTAssertNotEqual(newKey, oldKey, "an edit is a new submission")
        XCTAssertTrue(model.keptNotices.isEmpty, "the superseded notice is retired")
        // The old notice, pressed anyway (a stale view), sends nothing and
        // never clears the newer draft.
        let sent = bodies(Self.path).count
        await model.sendKept(stale)
        model.dismissKept(stale)
        XCTAssertEqual(bodies(Self.path).count, sent)
        let kept = KeptDecisionStore.load(scope: storedScope)
        XCTAssertEqual(kept.map(\.submission), [newKey])
        XCTAssertEqual(kept.first?.draft, "eu-west, edited")
    }

    func testSendAgainAndTheCardShareOneBusyState() async throws {
        _ = try await killedMidSubmit()
        pair()
        StubProtocol.on(Self.check, .init(status: 200, body: #"{"receipt":{"state":"pending","generation":3}}"#))
        let model = await launch()
        let notice = try XCTUnwrap(model.keptNotices.first)
        StubProtocol.on(Self.path, .init(status: 200, body: Self.recorded, delay: 0.5))
        let again = Task { await model.sendKept(notice) }
        while !model.busy.contains(Self.card) { await Task.yield() }
        let fromCard = await model.answer(try XCTUnwrap(model.pending.first), text: "eu-west")
        XCTAssertFalse(fromCard, "the card waits for Send again")
        await again.value
        XCTAssertEqual(bodies(Self.path).count, 1, "one send in flight per card")
        XCTAssertEqual(model.keptNotices.first?.text, "Recorded.")
        XCTAssertTrue(KeptDecisionStore.load(scope: storedScope).isEmpty)
    }

    func testAKeptApprovalIsSentAgainAsTheSameApproval() async throws {
        let queue = Self.queue.replacingOccurrences(of: #""kind":"human_request","#, with: #""kind":"human_request","action":"approval","#)
        pair(queue: queue)
        let first = await launch()
        let card = try XCTUnwrap(first.pending.first)
        StubProtocol.on(Self.path, Self.drop, Self.drop, Self.drop)
        let ok = await first.answer(card, text: "", approved: true)
        XCTAssertFalse(ok)
        let kept = try XCTUnwrap(KeptDecisionStore.load(scope: storedScope).first)
        XCTAssertEqual(kept.approval, "approved")
        XCTAssertEqual(kept.declined, false)
        StubProtocol.reset()

        pair(queue: queue)
        StubProtocol.on(Self.check, .init(status: 200, body: #"{"receipt":{"state":"pending","generation":3}}"#))
        let model = await launch()
        let notice = try XCTUnwrap(model.keptNotices.first)
        StubProtocol.on(Self.path, .init(status: 200, body: Self.recorded))
        await model.sendKept(notice)
        let body = try XCTUnwrap(bodies(Self.path).first)
        XCTAssertEqual(body["approval"] as? String, "approved", "Send again sends the same approval")
        XCTAssertEqual(body["submission"] as? String, kept.submission)
    }

    func testARecordKeptByAnOlderAppStillReads() throws {
        let entry = KeptDecision(card: "c", kind: .request, item: "r1", host: nil, submission: "k", generation: 1, sent: "s", title: "t", answer: "", declined: true, approval: "declined", at: Date())
        var object = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(entry)) as? [String: Any])
        XCTAssertEqual(try JSONDecoder().decode(KeptDecision.self, from: JSONEncoder().encode(entry)).approval, "declined")
        object["approval"] = nil
        let older = try JSONDecoder().decode(KeptDecision.self, from: JSONSerialization.data(withJSONObject: object))
        XCTAssertNil(older.approval)
        XCTAssertEqual(older.declined, true)
    }

    func testAKeptRecordUnderAnotherScopeOrTooOldIsDropped() {
        let entry = KeptDecision(card: "c", kind: .review, item: "rv1", host: nil, submission: "k", generation: 1, sent: "s", title: "t", disposition: "accepted", at: Date(timeIntervalSinceNow: -KeptDecisionStore.maxAge - 1))
        XCTAssertTrue(KeptDecisionStore.save(scope: "a", entries: [entry]))
        XCTAssertTrue(KeptDecisionStore.load(scope: "a").isEmpty, "too old")
        XCTAssertTrue(KeptDecisionStore.save(scope: "a", entries: [KeptDecision(card: "c", kind: .review, item: "rv1", host: nil, submission: "k", generation: 1, sent: "s", title: "t", at: Date())]))
        XCTAssertTrue(KeptDecisionStore.load(scope: "b").isEmpty)
        XCTAssertTrue(KeptDecisionStore.load(scope: "a").isEmpty, "removed, not left for later")
    }
}
