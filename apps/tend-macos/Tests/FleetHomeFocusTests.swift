import Foundation
import Testing
@testable import Tend

@Suite struct FleetHomeFocusTests {
    @Test func theShownItemStaysWhileItWaits() {
        #expect(FleetFocusSelection.next(current: "b", old: ["a", "b", "c"], new: ["b", "c"]) == "b")
        #expect(FleetFocusSelection.next(current: nil, old: [], new: ["a", "b"]) == "a")
    }

    @Test func anAnsweredItemGivesWayToTheOneAfterIt() {
        #expect(FleetFocusSelection.next(current: "b", old: ["a", "b", "c"], new: ["a", "c"]) == "c")
        // The one after it went too, and the last one falls back to the first.
        #expect(FleetFocusSelection.next(current: "b", old: ["a", "b", "c", "d"], new: ["a", "d"]) == "d")
        #expect(FleetFocusSelection.next(current: "c", old: ["a", "b", "c"], new: ["a", "b"]) == "a")
        #expect(FleetFocusSelection.next(current: "a", old: ["a"], new: []) == nil)
    }

    @Test func aUnitPickedOutsideTheListStays() {
        #expect(FleetFocusSelection.next(current: "running", old: ["a"], new: ["a", "b"]) == "running")
    }

    @Test func nextGoesRoundAndStopsAtOne() {
        #expect(FleetFocusSelection.following("a", in: ["a", "b"]) == "b")
        #expect(FleetFocusSelection.following("b", in: ["a", "b"]) == "a")
        #expect(FleetFocusSelection.following("a", in: ["a"]) == nil)
        #expect(FleetFocusSelection.following("other", in: ["a", "b"]) == "a")
        #expect(FleetFocusSelection.following(nil, in: []) == nil)
    }

    @Test func theScreensQuestionIsOneLine() throws {
        let ask = try #require(FleetChoiceDialog.parse("""
        › rotate the JWT signing keys

        ────────────────────────
          ? Which environments should rotate first?

           ❯ 1. staging, then prod on approval
             2. all environments at once
        """))
        #expect(FleetScreenQuestion.line(ask) == "Which environments should rotate first?")
        let command = try #require(FleetChoiceDialog.parse("""
          Would you like to run the following command?

          $ npx pod-install ios

        › 1. Yes, proceed (y)
          2. No, and tell Codex what to do differently (esc)
        """))
        #expect(FleetScreenQuestion.line(command) == "Would you like to run the following command? npx pod-install ios")
    }

    /// A permission's buttons say so when the dialog is longer than what
    /// they repeat, and a change in the part left out is another request.
    @Test func aLongRequestKeepsItsStart() throws {
        func screen(_ first: String) -> String {
            let lines = ["  Bash command", "", "    \(first)"] + (1...14).map { "    echo step \($0)" }
            return (lines + ["", "  Do you want to proceed?", "  ❯ 1. Yes", "    2. No"]).joined(separator: "\n")
        }
        let long = try #require(FleetChoiceDialog.open(screen("rm -rf build")))
        #expect(long.before?.contains("rm -rf build") == true)
        #expect(long.question.hasSuffix("Do you want to proceed?"))
        #expect(!long.question.contains("rm -rf"))
        #expect(!long.isSameQuestion(as: try #require(FleetChoiceDialog.open(screen("rm -rf /")))))
        let short = try #require(FleetChoiceDialog.open("  Bash command\n\n    ls\n\n  Do you want to proceed?\n  ❯ 1. Yes\n    2. No"))
        #expect(short.before == nil)
        #expect(short.question.contains("ls"))
        let codex = try #require(FleetChoiceDialog.open("""
          ran  cat src/auth/middleware.rs

          Would you like to run the following command?

          $ npm test

        › 1. Yes, proceed (y)
          2. No, and tell Codex what to do differently (esc)
        """))
        #expect(codex.question == "Would you like to run the following command?\n$ npm test")
    }
}
