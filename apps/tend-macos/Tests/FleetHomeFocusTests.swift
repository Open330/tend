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
        let narrow = try #require(FleetChoiceDialog.parse("""
          Would you like to make the following
          edits?

          Destination: orders.sql

        › 1. Yes, proceed (y)
          2. No, and tell Codex what to do
             differently (esc)
        """))
        #expect(FleetScreenQuestion.line(narrow) == "Would you like to make the following edits?")
    }

    /// A permission is compared by all that is above its options: what it
    /// runs can start far above, past a gap, or quote a dialog's words.
    @Test func aRequestIsTheSameOnlyWithTheSameScreenAboveIt() throws {
        func dialog(_ first: String, cursor: Int = 1, end: String = "Esc to cancel · Tab to amend") throws -> FleetChoiceDialog {
            let lines = ["  Bash command", "", "    \(first)", "", "", "  Would you like to continue?"]
                + (1...80).map { "    echo step \($0)" }
                + ["", "  Do you want to proceed?", cursor == 1 ? "  ❯ 1. Yes" : "    1. Yes", cursor == 2 ? "  ❯ 2. No" : "    2. No", "", "  \(end)"]
            return try #require(FleetChoiceDialog.open(lines.joined(separator: "\n")))
        }
        let shown = try dialog("rm -rf build")
        #expect(shown.isSameRequest(as: try dialog("rm -rf build")))
        #expect(shown.isSameRequest(as: try dialog("rm -rf build", cursor: 2), moved: true), "only the cursor moved")
        #expect(!shown.isSameRequest(as: try dialog("rm -rf build", cursor: 2)), "and not by Tend")
        #expect(!shown.isSameRequest(as: try dialog("rm -rf /", cursor: 2), moved: true))
        #expect(!shown.isSameRequest(as: try dialog("rm -rf /")))
        let greek = "echo ok\u{37E} rm -rf build", shell = "echo ok; rm -rf build"
        #expect(!(try dialog(greek).isSameRequest(as: try dialog(shell))))
        #expect(!(try dialog(greek).isSameRequest(as: try dialog(shell, cursor: 2), moved: true)))
        // A running tool's mark blinks, and a narrow pane wraps the option
        // under the cursor its own way.
        func narrow(_ mark: String, _ options: String) throws -> FleetChoiceDialog {
            try #require(FleetChoiceDialog.open("\(mark) Applying\n\nmake migrate-test\nProceed?\n\(options)\n\nEsc to cancel"))
        }
        #expect(try narrow("●", "❯ 1. Yes\n  2. Always: make\n     migrate-test").isSameRequest(
            as: try narrow(" ", "  1. Yes\n❯ 2. Always: make\n                migrate-\n                test"), moved: true))
        #expect(!(try narrow("●", "❯ 1. Yes\n  2. Always: git log *").isSameRequest(as: try narrow("●", "❯ 1. Yes\n  2. Always: git log*"), moved: true)))
        // Before any key, a line broken elsewhere is another screen.
        #expect(!(try narrow("●", "❯ 1. Yes\n  2. Always: git log\n     *").isSameRequest(as: try narrow("●", "❯ 1. Yes\n  2. Always: git log*"))))
        // One more line of options scrolls one line off a full pane's top.
        func scrolled(_ top: String, _ options: String) throws -> FleetChoiceDialog {
            try #require(FleetChoiceDialog.open("\(top)make migrate-test\nProceed?\n\(options)\n\nEsc to cancel"))
        }
        let full = try scrolled("one\ntwo\n", "❯ 1. Yes\n  2. Always: make test")
        #expect(full.isSameRequest(as: try scrolled("two\n", "  1. Yes\n❯ 2. Always: make\n                test"), moved: true))
        #expect(!full.isSameRequest(as: try scrolled("two\n", "  1. Yes\n❯ 2. Always: make test"), moved: true), "nothing pushed it off")
        #expect(!full.isSameRequest(as: try scrolled("", "  1. Yes\n❯ 2. Always: make\n                test"), moved: true))
        #expect(!full.isSameRequest(as: try scrolled("two\n", "❯ 1. Yes\n  2. Always: make\n     test")), "Tend moved nothing")
        // So is every line under the last option, however many there are.
        let long = "\n     one\n     two\n     three\n     "
        func under(_ last: String, cursor: Int = 1) throws -> FleetChoiceDialog {
            let rows = cursor == 1 ? "❯ 1. Yes\n  2. No" : "  1. Yes\n❯ 2. No"
            return try #require(FleetChoiceDialog.open("Proceed?\n\(rows)\(long)\(last)\n\nEsc to cancel"))
        }
        #expect(try under("Allow deletion?").isSameRequest(as: try under("Allow deletion?", cursor: 2), moved: true))
        #expect(!(try under("Allow deletion?").isSameRequest(as: try under("Allow deployment?"))))
        // Options followed by another prompt were quoted, not asked.
        for end in ["Allow this edit? (y/n)", "Description: Allow this edit? (y/n)", "Press Enter to allow deletion",
                    "Press enter to confirm", "Esc to cancel · Enter to delete", "Esc to cancel, or type yes"] {
            let quoted = try dialog("ls", end: end)
            #expect(!quoted.endsInHints, "\(end)")
            #expect(!quoted.isSameRequest(as: quoted), "\(end)")
        }
        for end in ["Esc to cancel", "tab to amend · esc to cancel", "Press enter to confirm or esc to go back",
                    "Esc to cancel · Tab to amend · ctrl+e to explain"] {
            #expect(try dialog("ls", end: end).endsInHints, "\(end)")
        }
    }
}
