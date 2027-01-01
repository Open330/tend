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

private func agentOnPane(_ state: String, _ note: String? = nil, id: String = "s1", kind: String = "claude_code", prompted: Bool = false) -> TendDialogHandoff.Row {
    TendDialogHandoff.Row(sessionID: id, kind: kind, state: state, notification: note, prompted: prompted)
}

private let setup = "Claude needs first-run setup — open the agent to answer"

/// One look at `agent`, then the step it gives.
private func step(_ handoff: inout TendDialogHandoff, _ agent: TendDialogHandoff.Row?, _ at: Date) -> TendDialogHandoff.Step {
    let look = handoff.look(at: agent)
    return handoff.observe(look, at: at)
}

@Test func answeredDialogReturnsToTheTaskOnceItStaysGone() {
    let start = Date(timeIntervalSince1970: 1_000)
    var handoff = TendDialogHandoff(pane: pane, origin: .action, agentSessionID: "s1", at: start)
    handoff.markShown()
    #expect(step(&handoff, agentOnPane("waiting_input", setup), start) == .wait)
    // Answered: the next dialog may be drawn a moment later.
    #expect(step(&handoff, agentOnPane("idle"), start + 1) == .wait)
    #expect(step(&handoff, agentOnPane("waiting_input", setup), start + 2) == .wait)
    #expect(step(&handoff, agentOnPane("working"), start + 3) == .wait)
    #expect(step(&handoff, agentOnPane("working"), start + 3 + TendDialogHandoff.settle) == .returnToTask)
}

@Test func theSettleCountsOnlyOnceTheAgentsTabIsInFront() {
    let start = Date(timeIntervalSince1970: 1_000)
    var handoff = TendDialogHandoff(pane: pane, origin: .action, agentSessionID: "s1", at: start)
    // Answered elsewhere (an inline Allow once) before the tab came up.
    #expect(step(&handoff, agentOnPane("working"), start + 1) == .wait)
    #expect(step(&handoff, agentOnPane("working"), start + 5) == .wait)
    handoff.markShown()
    #expect(step(&handoff, agentOnPane("working"), start + 6) == .wait)
    #expect(step(&handoff, agentOnPane("working"), start + 8) == .returnToTask)
}

@Test func aStoppedFailedOrReplacedAgentIsNotAnAnsweredDialog() {
    let start = Date(timeIntervalSince1970: 1_000)
    for agent in [
        agentOnPane("stopped"), agentOnPane("error"), agentOnPane("failed"),
        agentOnPane("working", id: "someone-else"), nil,
    ] {
        var handoff = TendDialogHandoff(pane: pane, origin: .action, agentSessionID: "s1", at: start)
        handoff.markShown()
        #expect(step(&handoff, agentOnPane("waiting_input", setup), start) == .wait)
        #expect(step(&handoff, agent, start + 5) == .drop, "\(String(describing: agent))")
    }
}

@Test func aStartReturnsOnceItsAgentIsLivePastTheStartupDialogs() {
    let start = Date(timeIntervalSince1970: 1_000)
    var handoff = TendDialogHandoff(pane: pane, origin: .start, at: start)
    // The startup dialogs are drawn before the agent is listed: no row,
    // then a starting one. A start waits for its agent.
    #expect(step(&handoff, nil, start + 1) == .wait)
    #expect(step(&handoff, agentOnPane("starting"), start + 2) == .wait)
    // Live, but the tab is not in front yet: no clock.
    #expect(step(&handoff, agentOnPane("idle", prompted: true), start + 3) == .wait)
    handoff.markShown()
    #expect(step(&handoff, agentOnPane("idle", prompted: true), start + 10) == .wait)
    #expect(step(&handoff, agentOnPane("working"), start + 10 + TendDialogHandoff.settle) == .returnToTask)
    // A dialog seen in between restarts the clock.
    var again = TendDialogHandoff(pane: pane, origin: .start, at: start)
    again.markShown()
    #expect(step(&again, agentOnPane("idle", prompted: true), start + 1) == .wait)
    #expect(step(&again, agentOnPane("waiting_input", setup), start + 2) == .wait)
    #expect(step(&again, agentOnPane("working"), start + 3) == .wait)
    #expect(step(&again, agentOnPane("working"), start + 5) == .returnToTask)
    // An agent that never comes up is left alone after the window.
    var quiet = TendDialogHandoff(pane: pane, origin: .start, at: start)
    quiet.markShown()
    #expect(step(&quiet, nil, start + TendDialogHandoff.startWindow + 1) == .drop)
    // Bound to the first live agent: another one on the pane ends it.
    var replaced = TendDialogHandoff(pane: pane, origin: .start, at: start)
    #expect(step(&replaced, agentOnPane("idle", prompted: true), start + 1) == .wait)
    #expect(step(&replaced, agentOnPane("waiting_input", setup, id: "other"), start + 2) == .drop)
}

// What tendd listed on a clean Mac with Claude Code 2.1.358: a stand-in row
// while the first dialog is up, then the session, idle, with the dialogs
// still on screen, then the prompt, then its permission question.
@Test func aStartFollowsItsAgentFromTheStandInRowToItsOwnSession() {
    let start = Date(timeIntervalSince1970: 1_000)
    let firstRun = "Open the agent to answer: the account has not been through Claude's first-run setup"
    func atTheDialogs() -> TendDialogHandoff {
        var handoff = TendDialogHandoff(pane: pane, origin: .start, at: start)
        handoff.markShown()
        #expect(step(&handoff, agentOnPane("waiting_input", firstRun, id: "synthetic-7:default:%7"), start + 150) == .wait)
        // The row may be away for a moment between the two.
        #expect(step(&handoff, nil, start + 155) == .wait)
        // Idle with the dialogs still up: not a reason to leave them, however
        // long the person reads.
        #expect(step(&handoff, agentOnPane("idle"), start + 156) == .wait)
        #expect(step(&handoff, agentOnPane("idle"), start + 170) == .wait)
        #expect(step(&handoff, agentOnPane("idle"), start + 300) == .wait)
        return handoff
    }
    var working = atTheDialogs()
    #expect(step(&working, agentOnPane("working", prompted: true), start + 301) == .wait)
    #expect(step(&working, agentOnPane("working", prompted: true), start + 303) == .returnToTask)
    // The list was read only once the agent already asked for a permission.
    var asking = atTheDialogs()
    #expect(step(&asking, agentOnPane("waiting_choice", "Open the agent to answer", prompted: true), start + 301) == .wait)
    #expect(step(&asking, agentOnPane("waiting_choice", "Open the agent to answer", prompted: true), start + 303) == .returnToTask)
    // Once its session is known, another one on the pane ends it.
    var replaced = atTheDialogs()
    #expect(step(&replaced, agentOnPane("working", id: "other", prompted: true), start + 301) == .drop)
    // Never answered: left as it is in the end.
    var unread = atTheDialogs()
    #expect(step(&unread, agentOnPane("idle"), start + 150 + TendDialogHandoff.answerWindow + 1) == .drop)
}

@Test func aStartEndsWhenItsAgentLeavesDuringTheDialogs() {
    let start = Date(timeIntervalSince1970: 1_000)
    let standIn = "synthetic-7:default:%7"
    // Another provider took the pane: not the agent that was started.
    var other = TendDialogHandoff(pane: pane, origin: .start, at: start)
    other.markShown()
    #expect(step(&other, agentOnPane("waiting_input", setup, id: standIn), start + 1) == .wait)
    #expect(step(&other, nil, start + 2) == .wait)
    #expect(step(&other, agentOnPane("working", id: "codex", kind: "codex", prompted: true), start + 3) == .drop)
    // Another provider under the same stand-in id, which names the pane.
    var sameRow = TendDialogHandoff(pane: pane, origin: .start, at: start)
    sameRow.markShown()
    #expect(step(&sameRow, agentOnPane("waiting_input", setup, id: standIn), start + 1) == .wait)
    #expect(step(&sameRow, agentOnPane("idle", id: standIn, kind: "codex"), start + 3) == .drop)
    // Answer in Agent knows the provider before its first look.
    var asked = TendDialogHandoff(pane: pane, origin: .action, agentSessionID: standIn, kind: "claude_code", at: start)
    asked.markShown()
    #expect(step(&asked, agentOnPane("working", id: "codex", kind: "codex", prompted: true), start + 1) == .drop)
    // No agent came back.
    var gone = TendDialogHandoff(pane: pane, origin: .start, at: start)
    gone.markShown()
    #expect(step(&gone, agentOnPane("waiting_input", setup, id: standIn), start + 1) == .wait)
    #expect(step(&gone, nil, start + 2 + TendDialogHandoff.replacementWindow) == .drop)
}

// A row read from the screen alone names no provider until its process is
// found: that is the same agent, and once named another one is not.
@Test func aStartKeepsAnAgentWhoseProviderIsNamedLater() {
    let start = Date(timeIntervalSince1970: 1_000)
    let standIn = "synthetic-7:default:%7"
    for named in [agentOnPane("waiting_input", setup, id: standIn), agentOnPane("idle")] {
        var handoff = TendDialogHandoff(pane: pane, origin: .start, at: start)
        handoff.markShown()
        #expect(step(&handoff, agentOnPane("waiting_input", setup, id: standIn, kind: "unknown"), start + 1) == .wait)
        #expect(step(&handoff, named, start + 2) == .wait)
        var other = handoff
        #expect(step(&handoff, agentOnPane("working", prompted: true), start + 3) == .wait)
        #expect(step(&handoff, agentOnPane("working", prompted: true), start + 5) == .returnToTask)
        #expect(step(&other, agentOnPane("idle", id: standIn, kind: "codex"), start + 3) == .drop)
    }
}

// An agent without hooks keeps its stand-in row and never reports a prompt.
@Test func aStartReturnsForAnAgentThatNeverReportsItsSession() {
    let start = Date(timeIntervalSince1970: 1_000)
    var handoff = TendDialogHandoff(pane: pane, origin: .start, at: start)
    handoff.markShown()
    #expect(step(&handoff, agentOnPane("waiting_input", setup, id: "synthetic-7:default:%7"), start + 1) == .wait)
    #expect(step(&handoff, agentOnPane("idle", id: "synthetic-7:default:%7"), start + 5) == .wait)
    #expect(step(&handoff, agentOnPane("idle", id: "synthetic-7:default:%7"), start + 7) == .returnToTask)
    // Listed idle before its dialog was read: the person is still at it.
    var early = TendDialogHandoff(pane: pane, origin: .start, at: start)
    early.markShown()
    #expect(step(&early, agentOnPane("idle", id: "synthetic-7:default:%7"), start + 1) == .wait)
    #expect(step(&early, agentOnPane("idle", id: "synthetic-7:default:%7"), start + 6) == .wait)
    #expect(step(&early, agentOnPane("waiting_input", setup, id: "synthetic-7:default:%7"), start + 7) == .wait)
    // No dialog at all, and idle stays.
    var none = TendDialogHandoff(pane: pane, origin: .start, at: start)
    none.markShown()
    #expect(step(&none, agentOnPane("idle", id: "synthetic-7:default:%7"), start + 1) == .wait)
    #expect(step(&none, agentOnPane("idle", id: "synthetic-7:default:%7"), start + 1 + TendDialogHandoff.unseenSettle) == .returnToTask)
}

@Test func answerInAgentOnTheStandInRowFollowsTheSessionToo() {
    let start = Date(timeIntervalSince1970: 1_000)
    var handoff = TendDialogHandoff(pane: pane, origin: .action, agentSessionID: "synthetic-7:default:%7", at: start)
    handoff.markShown()
    #expect(step(&handoff, agentOnPane("waiting_input", setup, id: "synthetic-7:default:%7"), start) == .wait)
    #expect(step(&handoff, nil, start + 0.5) == .wait)
    #expect(step(&handoff, agentOnPane("idle"), start + 1) == .wait)
    #expect(step(&handoff, agentOnPane("idle"), start + 5) == .wait)
    #expect(step(&handoff, agentOnPane("working", prompted: true), start + 6) == .wait)
    #expect(step(&handoff, agentOnPane("working", prompted: true), start + 8) == .returnToTask)
    // An agent that never reports a session: idle is past its dialog.
    var hookless = TendDialogHandoff(pane: pane, origin: .action, agentSessionID: "synthetic-7:default:%7", at: start)
    hookless.markShown()
    #expect(step(&hookless, agentOnPane("idle", id: "synthetic-7:default:%7"), start + 1) == .wait)
    #expect(step(&hookless, agentOnPane("idle", id: "synthetic-7:default:%7"), start + 3) == .returnToTask)
}

@Test func theHandoffAttachWaitsForTheSlotAndStopsOnFailure() {
    let other = TendWatchPaneIdentity(hostAlias: "local", socket: "/tmp/tmux-501/default", paneID: "%8")
    func attach(_ handoff: TendWatchPaneIdentity?, attached: Bool = false, inFlight: Bool = false, busy: Bool = false, failed: Bool = false) -> Bool {
        TendDialogHandoff.shouldAttach(handoffPane: handoff, pane: pane, attached: attached, inFlight: inFlight, slotBusy: busy, failed: failed)
    }
    #expect(attach(pane))
    #expect(!attach(nil))
    #expect(!attach(other))
    #expect(!attach(pane, attached: true))
    #expect(!attach(pane, inFlight: true))
    // Another attach holds the slot: wait, then attach once it is free.
    #expect(!attach(pane, busy: true))
    // A failed attach waits for Try Again.
    #expect(!attach(pane, failed: true))
}

private func hostedAgent(_ id: String, state: String, note: String? = nil, paneID: String?, local: Bool = true) throws -> TendHostedAgent {
    var fields: [String: Any] = ["kind": "claude_code", "agent_session_id": id, "state": state]
    if let note { fields["last_notification"] = note }
    let agent = try JSONDecoder().decode(TendAgent.self, from: JSONSerialization.data(withJSONObject: fields))
    let pane = try paneID.map { paneID in
        try JSONDecoder().decode(TendPaneInfo.self, from: JSONSerialization.data(withJSONObject: [
            "pane_id": paneID, "session_id": "$1", "session": "work", "window_id": "@1", "window_name": "w",
            "window_index": "0", "pane_index": "0", "current_command": "claude", "title": "",
            "current_path": "/Users/me/src/app",
        ] as [String: Any]))
    }
    let host = TendFleetHostIdentity(alias: local ? "local" : "mini", local: local, state: "online", mode: "control")
    return TendHostedAgent(host: host, agent: agent, pane: pane)
}

private func work(focus: TendHostedAgent?, agents: [TendHostedAgent], lane: FleetLane = .needsYou) -> FleetWork {
    FleetWork(source: .agent("u"), title: "u", repo: nil, lane: lane, stages: [], headline: "", since: nil,
              agents: agents, focus: focus, handledLimit: false)
}

@Test func answerInAgentPicksAWaitingParticipantWhenTheFocusIsNotOne() throws {
    let asking = try hostedAgent("a", state: "waiting_input", note: "Which way?", paneID: "%1")
    let trust = try hostedAgent("b", state: "waiting_input", note: setup, paneID: "%2")
    let permission = try hostedAgent("c", state: "waiting_choice", note: "Claude approval required: Write", paneID: "%3")
    // The focus waits on a question in words; another participant on a
    // provider dialog is the one to answer in its terminal.
    #expect(TendDialogHandoff.target(work(focus: asking, agents: [asking, trust]))?.agent.agentSessionID == "b")
    // The focus first, when it is one.
    #expect(TendDialogHandoff.target(work(focus: permission, agents: [trust, permission]))?.agent.agentSessionID == "c")
    // Only local agents with a pane, and only in Your turn.
    let remote = try hostedAgent("d", state: "waiting_input", note: setup, paneID: "%4", local: false)
    let paneless = try hostedAgent("e", state: "waiting_input", note: setup, paneID: nil)
    #expect(TendDialogHandoff.target(work(focus: remote, agents: [remote, paneless])) == nil)
    #expect(TendDialogHandoff.target(work(focus: trust, agents: [trust], lane: .running)) == nil)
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

@Test func aResultThatArrivesWhileThePanelIsOpenIsBroughtIntoView() {
    #expect(TaskResult.newResult(before: [], after: ["r1"]) == "r1")
    #expect(TaskResult.newResult(before: ["r1"], after: ["r1", "r2"]) == "r2")
    // An accepted result leaving, or nothing new: nothing to scroll to.
    #expect(TaskResult.newResult(before: ["r1"], after: []) == nil)
    #expect(TaskResult.newResult(before: ["r1"], after: ["r1"]) == nil)
}
