import Foundation
import Testing
@testable import Tend

@Suite struct ReviewEvidenceTests {
    @Test func anAvailableDiffDecodesAndSkipsARowItCannotRead() throws {
        let json = """
        {"ok":true,"review_evidence_diff":{"review_id":"rv_1","host":"rtzr","status":"available",
         "base_revision":"\(String(repeating: "a", count: 40))","revision":"\(String(repeating: "b", count: 40))",
         "summary":{"files":3,"added":12,"deleted":4,"binary":1},
         "files":[{"path":"src/a.rs","status":"M","added":10,"deleted":4},
                  {"path":"new.rs","old_path":"old.rs","status":"R"},
                  {"status":"M"}],
         "files_omitted":5,"private_paths_omitted":2,"diff":"diff --git a/src/a.rs b/src/a.rs","truncated":true}}
        """
        let response = try JSONDecoder().decode(TendIPCResponse.self, from: Data(json.utf8))
        let evidence = try #require(response.reviewEvidenceDiff?.value)
        #expect(evidence.isAvailable)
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
    }
}
