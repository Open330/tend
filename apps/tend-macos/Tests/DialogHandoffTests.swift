import Foundation
import Testing
@testable import Tend

// C9-B: the provider-dialog handoff and the finish row's bound patch.

private let pane = TendWatchPaneIdentity(hostAlias: "local", socket: "/tmp/tmux-501/default", paneID: "%7")

@Test func providerDialogsAreTheOnesTheProviderDrawsInItsTerminal() {
    let waits = [
        "Claude needs first-run setup — open the agent to answer",
        "Claude is asking you to trust this folder — open the agent to answer",
        "Codex is asking you to sign in — open the agent to answer",
        "Open the agent to answer",
        "Provider permission requested",
        "Claude approval required: Claude needs your permission to use Write",
        "codex permission: run tests",
        "did not start: the account is not signed in (Claude: \"Not logged in · Please run /login\")",
    ]
    for note in waits {
        #expect(TendDialogHandoff.isProviderDialog(state: "waiting_input", notification: note), "\(note)")
        #expect(TendDialogHandoff.isProviderDialog(state: "waiting_choice", notification: note), "\(note)")
        // Only while the agent still waits on it.
        #expect(!TendDialogHandoff.isProviderDialog(state: "working", notification: note), "\(note)")
    }
    // A question the agent asks in words is answered on Home, not here.
    #expect(!TendDialogHandoff.isProviderDialog(state: "waiting_input", notification: "Where should the sandbox live?"))
    #expect(!TendDialogHandoff.isProviderDialog(state: "waiting_input", notification: nil))
}

@Test func answeredDialogReturnsToTheTaskOnceItStaysGone() {
    let start = Date(timeIntervalSince1970: 1_000)
    var handoff = TendDialogHandoff(pane: pane, origin: .action, at: start)
    #expect(handoff.observe(dialog: true, shown: true, at: start) == .wait)
    // Answered: the next dialog may be drawn a moment later.
    #expect(handoff.observe(dialog: false, shown: true, at: start + 1) == .wait)
    #expect(handoff.observe(dialog: true, shown: true, at: start + 2) == .wait)
    #expect(handoff.observe(dialog: false, shown: true, at: start + 3) == .wait)
    #expect(handoff.observe(dialog: false, shown: true, at: start + 3 + TendDialogHandoff.settle) == .returnToTask)
}

@Test func aStartWaitsForItsFirstDialogAndNeverReturnsWithoutOne() {
    let start = Date(timeIntervalSince1970: 1_000)
    var handoff = TendDialogHandoff(pane: pane, origin: .start, at: start)
    // The tab is not in front yet, and the agent has drawn nothing.
    #expect(handoff.observe(dialog: false, shown: false, at: start + 1) == .wait)
    #expect(handoff.observe(dialog: false, shown: true, at: start + 10) == .wait)
    #expect(handoff.observe(dialog: false, shown: true, at: start + 20) == .wait)
    // A start that never met a dialog had none: it ends, without a return.
    var quiet = handoff
    #expect(quiet.observe(dialog: false, shown: true, at: start + TendDialogHandoff.startWindow + 1) == .drop)
    // The startup dialogs come, are answered, and stay gone.
    #expect(handoff.observe(dialog: true, shown: true, at: start + 21) == .wait)
    #expect(handoff.observe(dialog: false, shown: true, at: start + 30) == .wait)
    #expect(handoff.observe(dialog: false, shown: true, at: start + 32) == .returnToTask)
}

@Test func aPersonWhoMovedOnIsNeverPulledBack() {
    let start = Date(timeIntervalSince1970: 1_000)
    var handoff = TendDialogHandoff(pane: pane, origin: .action, at: start)
    #expect(handoff.observe(dialog: true, shown: true, at: start) == .wait)
    #expect(handoff.observe(dialog: false, shown: false, at: start + 5) == .drop)
    // The agent left its pane: nothing to wait for.
    var gone = TendDialogHandoff(pane: pane, origin: .action, at: start)
    #expect(gone.observe(dialog: nil, shown: true, at: start + 1) == .drop)
}

@Test func theFinishRowNamesTheBoundPatch() throws {
    let accepted = """
    {"accepted": true, "owner": true,
     "accepted_patch": {"digest": "ab12cd34ef56ab12cd34", "generation": 2, "checkout_digest": "ff"}}
    """
    let status = try JSONDecoder().decode(TaskFinishModel.OwnerStatus.self, from: Data(accepted.utf8))
    #expect(status.acceptedPatch?.shortLabel == "Patch ab12cd34ef56 · result 2")
    let decision = TaskFinishModel.owner([(TendFleetHostIdentity(alias: "a", local: false, state: "online", mode: "control"), status)])
    #expect(decision.patch?.digest == "ab12cd34ef56ab12cd34")
    // Accepted without a complete patch: said so, never a digest.
    let incomplete = try JSONDecoder().decode(
        TendReviewItem.AcceptedPatch.self,
        from: Data(#"{"incomplete": "overlapping edits", "generation": 3, "checkout_digest": "ff"}"#.utf8)
    )
    #expect(incomplete.shortLabel == "Accepted without a complete patch")
    // An older tendd names none, and a binding this app cannot read is
    // left out rather than failing the status.
    let older = try JSONDecoder().decode(TaskFinishModel.OwnerStatus.self, from: Data(#"{"accepted": true}"#.utf8))
    #expect(older.acceptedPatch == nil)
    let odd = try JSONDecoder().decode(
        TaskFinishModel.OwnerStatus.self, from: Data(#"{"accepted": true, "accepted_patch": "x"}"#.utf8)
    )
    #expect(odd.accepted && odd.acceptedPatch == nil)
}
