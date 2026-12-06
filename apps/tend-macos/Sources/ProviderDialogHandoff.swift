// The provider-dialog handoff (C9-B): when a task's agent is blocked on a
// provider dialog (first-run setup, sign-in, folder trust, a permission),
// one action takes the person to that dialog with the terminal already
// attached and focused, and once the dialog is answered Tend takes them
// back to the task's panel on Home. Start does the same for the startup
// dialogs of the agent it opens.
import Foundation

struct TendDialogHandoff: Equatable {
    enum Origin: Equatable {
        /// Start opened the agent's tab: its first dialog may still come.
        case start
        /// The person chose Answer in Agent for a dialog on screen.
        case action
    }

    /// What one look at the agent says to do.
    enum Step: Equatable {
        case wait
        /// The dialog is answered: back to the task on Home.
        case returnToTask
        /// Over without going back: the person moved on, the agent is gone,
        /// or a start never met a dialog.
        case drop
    }

    let pane: TendWatchPaneIdentity
    let origin: Origin
    let startedAt: Date
    private(set) var seenDialog: Bool
    private(set) var shown = false
    private(set) var clearSince: Date?

    /// How long the dialog must stay gone: consecutive dialogs (theme,
    /// security notes, trust) redraw one after another, and the screen is
    /// read between them.
    static let settle: TimeInterval = 1.5
    /// A start that meets no dialog in this long had none to answer.
    static let startWindow: TimeInterval = 120

    init(pane: TendWatchPaneIdentity, origin: Origin, at now: Date = Date()) {
        self.pane = pane
        self.origin = origin
        startedAt = now
        // The action is offered only while a dialog is on screen.
        seenDialog = origin == .action
    }

    /// `dialog` is whether the pane's agent waits on a provider dialog now,
    /// nil when the pane has no agent any more; `shown` is whether the
    /// agent's tab is the one in front.
    mutating func observe(dialog: Bool?, shown isShown: Bool, at now: Date) -> Step {
        if isShown {
            shown = true
        } else if shown {
            // The person went elsewhere: never pull them back.
            return .drop
        }
        guard let dialog else { return .drop }
        if dialog {
            seenDialog = true
            clearSince = nil
            return .wait
        }
        guard seenDialog else {
            return now.timeIntervalSince(startedAt) > Self.startWindow ? .drop : .wait
        }
        let since = clearSince ?? now
        clearSince = since
        return now.timeIntervalSince(since) >= Self.settle ? .returnToTask : .wait
    }

    /// The agent waits on a dialog the provider draws in its terminal:
    /// first-run setup, sign-in, folder or settings trust (tendd's startup
    /// notes all end "open the agent to answer"), or a tool permission.
    static func isProviderDialog(state: String, notification: String?) -> Bool {
        guard ["waiting_input", "waiting_choice"].contains(state), let note = notification else { return false }
        return note.hasSuffix("open the agent to answer")
            || note.hasPrefix("Open the agent to answer")
            || note == "Provider permission requested"
            || note.hasPrefix("Claude approval required:")
            || note.hasPrefix("codex permission:")
            || note.hasPrefix("did not start: the account is not signed in")
    }

    static func isProviderDialog(_ hosted: TendHostedAgent) -> Bool {
        isProviderDialog(state: hosted.agent.state, notification: hosted.agent.lastNotification)
    }

    /// The unit's agent Answer in Agent goes to: a local agent with a pane,
    /// waiting on a provider dialog. Nil when the unit has none.
    static func target(_ work: FleetWork) -> TendHostedAgent? {
        guard work.lane == .needsYou, let focus = work.focus,
              focus.host.local, focus.pane != nil, isProviderDialog(focus) else { return nil }
        return focus
    }
}

extension AppModel {
    /// Answer in Agent: the agent's tab, attached and focused, and back to
    /// the task once the dialog is answered. Without a live pane, the
    /// agent's page, as Open does.
    func answerProviderDialog(_ hosted: TendHostedAgent) {
        guard let pane = TendAgentAttentionCenter.paneIdentity(for: hosted),
              executionSnapshot.watchPane(id: pane) != nil else {
            select(.agent(hosted.id))
            return
        }
        beginDialogHandoff(TendDialogHandoff(pane: pane, origin: .action))
        selectWatchPane(pane)
    }

    /// Start opened `pane`: its startup dialogs are answered there with the
    /// terminal focused, then Home takes over.
    func beginStartHandoff(_ pane: TendWatchPaneIdentity) {
        beginDialogHandoff(TendDialogHandoff(pane: pane, origin: .start))
    }

    /// Stay on the agent's tab: no return when the dialog is answered.
    func cancelDialogHandoff() {
        dialogHandoffTask?.cancel()
        dialogHandoffTask = nil
        dialogHandoff = nil
        dialogHandoffPane = nil
    }

    private func beginDialogHandoff(_ handoff: TendDialogHandoff) {
        dialogHandoffTask?.cancel()
        dialogHandoff = handoff
        dialogHandoffPane = handoff.pane
        let startedAt = handoff.startedAt
        dialogHandoffTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(400))
                guard let self, !Task.isCancelled,
                      self.dialogHandoff?.startedAt == startedAt else { return }
                if self.stepDialogHandoff() { return }
            }
        }
    }

    /// One look at the agent; true when the handoff is over.
    private func stepDialogHandoff() -> Bool {
        guard var handoff = dialogHandoff else { return true }
        let agent = hostedAgents.first { TendAgentAttentionCenter.paneIdentity(for: $0) == handoff.pane }
        let step = handoff.observe(
            dialog: agent.map(TendDialogHandoff.isProviderDialog),
            shown: sidebarSelection == .pane(handoff.pane),
            at: Date()
        )
        dialogHandoff = handoff
        switch step {
        case .wait:
            return false
        case .drop:
            cancelDialogHandoff()
            return true
        case .returnToTask:
            let unit = agent.flatMap { agent in
                homeWorks.first { $0.agents.contains { $0.id == agent.id } }?.id
            }
            cancelDialogHandoff()
            pendingHomeUnitID = unit
            showHome()
            return true
        }
    }
}
