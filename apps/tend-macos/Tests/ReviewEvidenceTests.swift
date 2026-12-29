import Foundation
import Testing
@testable import Tend

@Suite struct ReviewEvidenceTests {
    @Test func anAvailableDiffDecodesAndSkipsARowItCannotRead() throws {
        let json = """
        {"ok":true,"review_evidence_diff":{"review_id":"rv_1","host":"rtzr","status":"available",
         "base_revision":"\(String(repeating: "a", count: 40))","revision":"\(String(repeating: "b", count: 40))",
         "patch_digest":"\(String(repeating: "e", count: 64))",
         "summary":{"files":3,"added":12,"deleted":4,"binary":1},
         "files":[{"path":"src/a.rs","status":"M","added":10,"deleted":4},
                  {"path":"new.rs","old_path":"old.rs","status":"R"},
                  {"status":"M"}],
         "files_omitted":5,"private_paths_omitted":2,"diff":"diff --git a/src/a.rs b/src/a.rs","truncated":true}}
        """
        let response = try JSONDecoder().decode(TendIPCResponse.self, from: Data(json.utf8))
        let evidence = try #require(response.reviewEvidenceDiff?.value)
        #expect(evidence.isAvailable)
        #expect(evidence.patchDigest == String(repeating: "e", count: 64))
        #expect(evidence.host == "rtzr")
        #expect(evidence.summary == TendReviewEvidence.Summary(files: 3, added: 12, deleted: 4, binary: 1))
        #expect(evidence.files.map(\.name) == ["src/a.rs", "old.rs → new.rs"])
        #expect(evidence.filesOmitted == 5)
        #expect(evidence.privatePathsOmitted == 2)
        #expect(evidence.truncated)
    }

    @Test func anUnavailableDiffSaysWhyInTheHostsWords() throws {
        let json = """
        {"review_id":"rv_2","host":"mac","status":"unavailable","reason":"some_new_reason","message":"The source host could not be reached."}
        """
        let evidence = try JSONDecoder().decode(TendReviewEvidence.self, from: Data(json.utf8))
        #expect(!evidence.isAvailable)
        #expect(evidence.unavailableText == "The source host could not be reached.")
        let bare = try JSONDecoder().decode(TendReviewEvidence.self, from: Data(#"{"review_id":"rv_3","status":"unavailable","reason":"no_revision"}"#.utf8))
        #expect(bare.unavailableText == "no_revision")
        // A result without a patch is no fault; a host out of reach is one.
        #expect(bare.hasNoPatch)
        #expect(!evidence.hasNoPatch)
    }
}

@MainActor
@Suite struct ReviewEvidenceStoreTests {
    @Test func anotherHostIsReadOnlyUnderControlAndLosesWhatWasReadWhenItLeaves() {
        let local = TendFleetHostIdentity(alias: "mac", local: true, state: "online", mode: "local")
        let control = TendFleetHostIdentity(alias: "rtzr", local: false, state: "online", mode: "control")
        let observe = TendFleetHostIdentity(alias: "rtzr", local: false, state: "online", mode: "observe")
        #expect(ReviewEvidenceStore.readable(local))
        #expect(ReviewEvidenceStore.readable(control))
        #expect(!ReviewEvidenceStore.readable(observe))

        let store = ReviewEvidenceStore()
        let entry = store.entry(reviewID: "rv_x", host: "rtzr")
        #expect(store.entry(reviewID: "rv_x", host: "rtzr") === entry, "one entry per review")
        let client = TendIPCClient(socketPath: "/tmp/tend-evidence-test.sock") { _, _ in Data() }
        store.load(reviewID: "rv_x", host: control, client: client)
        #expect(entry.phase == .loading)
        // Observe mode: what was read or being read goes, and a late reply
        // never lands.
        store.load(reviewID: "rv_x", host: observe, client: client)
        #expect(entry.phase == nil)
    }

    @Test func aHostLeavingControlClearsItsDiffsWithNothingOnScreen() {
        let store = ReviewEvidenceStore()
        let control = TendFleetHostIdentity(alias: "rtzr", local: false, state: "online", mode: "control")
        let entry = store.entry(reviewID: "rv_y", host: "rtzr")
        let client = TendIPCClient(socketPath: "/tmp/tend-evidence-test.sock") { _, _ in Data() }
        store.load(reviewID: "rv_y", host: control, client: client)
        #expect(entry.phase == .loading)
        store.hostsChanged([("mac", true, "local"), ("rtzr", false, "control")])
        #expect(entry.phase == .loading, "still in control: kept")
        store.hostsChanged([("mac", true, "local"), ("rtzr", false, "observe")])
        #expect(entry.phase == nil, "observe mode: cleared with no view mounted")
        store.load(reviewID: "rv_y", host: control, client: client)
        #expect(entry.phase == .loading, "back in control: read again")
    }
}
