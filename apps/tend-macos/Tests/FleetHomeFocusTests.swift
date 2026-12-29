import Foundation
import Testing
@testable import Tend

@Suite struct FleetHomeFocusTests {
    @Test func theShownItemStaysWhileItWaits() {
        #expect(FleetFocusSelection.next(current: "b", old: ["a", "b", "c"], new: ["b", "c"], typing: false) == "b")
        #expect(FleetFocusSelection.next(current: nil, old: [], new: ["a", "b"], typing: false) == "a")
    }

    @Test func anAnsweredItemGivesWayToTheOneAfterIt() {
        #expect(FleetFocusSelection.next(current: "b", old: ["a", "b", "c"], new: ["a", "c"], typing: false) == "c")
        // The one after it went too, and the last one falls back to the first.
        #expect(FleetFocusSelection.next(current: "b", old: ["a", "b", "c", "d"], new: ["a", "d"], typing: false) == "d")
        #expect(FleetFocusSelection.next(current: "c", old: ["a", "b", "c"], new: ["a", "b"], typing: false) == "a")
        #expect(FleetFocusSelection.next(current: "a", old: ["a"], new: [], typing: false) == nil)
    }

    @Test func typingNeverMovesToAnotherAgent() {
        #expect(FleetFocusSelection.next(current: "b", old: ["a", "b", "c"], new: ["a", "c"], typing: true) == "b")
    }

    @Test func aUnitPickedOutsideTheListStays() {
        #expect(FleetFocusSelection.next(current: "running", old: ["a"], new: ["a", "b"], typing: false) == "running")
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
}
