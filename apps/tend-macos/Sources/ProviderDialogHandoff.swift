// The provider-dialog handoff (C9-B): when a task's agent is blocked on a
// provider dialog (first-run setup, sign-in, folder trust, a permission),
// one action takes the person to that dialog with the terminal already
// attached and focused, and once the dialog is answered Tend takes them
// back to the task's panel on Home. Start does the same for the startup
// dialogs of the agent it opens.
import Foundation

struct TendDialogHandoff: Equatable {
    enum Origin: Equatable {
        /// Start opened the agent's tab: back to the task once the agent is
        /// live past its startup dialogs.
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

    /// What one look at the pane's agent found.
    enum Look: Equatable {
        /// The agent still waits on a provider dialog.
        case dialog
        /// The agent is live and past the dialog: working, idle, done, or
        /// asking something else.
        case past
        /// A starting agent is listed but nothing shows its dialogs are
        /// answered: Claude is listed under its session, idle, while its
        /// first-run dialogs are still on screen. Its first prompt tells.
        case starting
        /// Not the outcome the person was sent for: the pane or its agent
        /// is gone, or the agent stopped or failed.
        case ended
        /// Another agent has the pane.
        case replaced
    }

    let pane: TendWatchPaneIdentity
    let origin: Origin
    let startedAt: Date
    /// The agent the handoff is for: the one asked about, or for a start
    /// the first agent seen on the pane. Another agent there ends it.
    private(set) var agentSessionID: String?
    /// That agent's provider: a stand-in id names only the pane, so the
    /// provider tells another agent there. Nil until tendd knows it: a row
    /// read from the screen alone is `unknown` until its process is found.
    private(set) var kind: String?
    /// The agent's startup dialogs are what the person answers: a start, or
    /// an action on a pane whose agent had not reported its session yet.
    private(set) var startup: Bool
    private(set) var seenDialog: Bool
    /// The agent's tab has been the one in front (the settle counts only
    /// from then: the person is at the dialog).
    private(set) var shown = false
    private(set) var clearSince: Date?
    /// The last look that told where the agent is: at a dialog, or past it.
    /// The start, before any.
    private(set) var lastTold: Date

    /// How long the dialog must stay gone: consecutive dialogs (theme,
    /// security notes, trust) redraw one after another, and the screen is
    /// read between them.
    static let settle: TimeInterval = 1.5
    /// A start whose agent is not live in this long is left as it is.
    static let startWindow: TimeInterval = 120
    /// How long an agent may be listed with nothing telling whether its
    /// startup dialogs are answered: a person reads them in their own time.
    static let answerWindow: TimeInterval = 600
    /// How long the pane may have no agent between the stand-in row and the
    /// agent's own session (the list is read every few seconds).
    static let replacementWindow: TimeInterval = 10
    /// How long a stand-in row must read as past a dialog none was seen of:
    /// tendd lists it idle a moment before it reads the dialog on screen,
    /// and the app may hold that reading until its next one.
    static let unseenSettle: TimeInterval = 10

    init(pane: TendWatchPaneIdentity, origin: Origin, agentSessionID: String? = nil, kind: String? = nil, at now: Date = Date()) {
        self.pane = pane
        self.origin = origin
        self.agentSessionID = agentSessionID
        self.kind = Self.known(kind)
        startedAt = now
        lastTold = now
        startup = origin == .start || agentSessionID.map(Self.isPlaceholder) ?? false
        // The action is offered only while a dialog is on screen.
        seenDialog = origin == .action
    }

    /// The agent's tab came to the front.
    mutating func markShown() { shown = true }

    /// One listed agent, as a look reads it.
    struct Row {
        let sessionID: String
        let kind: String
        let state: String
        let notification: String?
        /// The agent took a prompt: it is past its startup dialogs.
        let prompted: Bool
    }

    /// tendd lists an agent found on a pane under a stand-in id until the
    /// agent's own session is known (`SYNTHETIC_SESSION_PREFIX`).
    static func isPlaceholder(_ sessionID: String) -> Bool { sessionID.hasPrefix("synthetic-") }

    private static func known(_ kind: String?) -> String? { kind == "unknown" ? nil : kind }

    /// What a look at the pane's agent says. `agent` is the agent on the
    /// pane now (nil when there is none, or the pane is gone).
    mutating func look(at agent: Row?) -> Look {
        guard let agent else { return .ended }
        if let kind, let now = Self.known(agent.kind), kind != now { return .replaced }
        if let bound = agentSessionID, bound != agent.sessionID {
            // The same agent under its own id is not another agent.
            guard Self.isPlaceholder(bound), !Self.isPlaceholder(agent.sessionID) else { return .replaced }
        }
        let dialog = Self.isProviderDialog(state: agent.state, notification: agent.notification)
        if Self.liveStates.contains(agent.state) {
            // Bound to the first live agent seen on the pane.
            agentSessionID = agent.sessionID
            kind = Self.known(agent.kind) ?? kind
        }
        // Startup is over with the first prompt: a permission asked after it
        // is a later question, which Home shows.
        if startup, agent.prompted, Self.liveStates.contains(agent.state) { return .past }
        if dialog { return .dialog }
        // A stand-in row's state is read from the screen, and its agent may
        // never report a prompt: idle there is past the dialog.
        if startup, agent.state == "idle", !Self.isPlaceholder(agent.sessionID) { return .starting }
        return Self.liveStates.contains(agent.state) ? .past : .ended
    }

    /// States of an agent that got past its dialog. Stopped, error, failed
    /// or rate-limited rows are not an answered dialog.
    static let liveStates: Set<String> = ["working", "idle", "done", "waiting_input", "waiting_choice"]

    mutating func observe(_ look: Look, at now: Date) -> Step {
        switch look {
        case .ended where startup && agentSessionID == nil:
            // A start's agent is not listed during its startup dialogs, or
            // is still starting: until it is, only the window ends the wait.
            return now.timeIntervalSince(startedAt) > Self.startWindow ? .drop : .wait
        case .ended where startup && agentSessionID.map(Self.isPlaceholder) ?? false:
            clearSince = nil
            return now.timeIntervalSince(lastTold) > Self.replacementWindow ? .drop : .wait
        case .ended, .replaced:
            return .drop
        case .dialog:
            seenDialog = true
            clearSince = nil
            lastTold = now
            return .wait
        case .starting:
            clearSince = nil
            return now.timeIntervalSince(lastTold) > Self.answerWindow ? .drop : .wait
        case .past:
            lastTold = now
            // A start is over once its agent is live past any dialog: its
            // startup dialogs may not have been seen.
            guard seenDialog || startup else {
                return now.timeIntervalSince(startedAt) > Self.startWindow ? .drop : .wait
            }
            // Not before the person is at the agent's tab.
            guard shown else { return .wait }
            let since = clearSince ?? now
            clearSince = since
            let unseen = !seenDialog && agentSessionID.map(Self.isPlaceholder) ?? false
            return now.timeIntervalSince(since) >= (unseen ? Self.unseenSettle : Self.settle) ? .returnToTask : .wait
        }
    }

    /// Whether the agent's tab should attach for this handoff now: nothing
    /// attached or attaching here, and the one attach slot free (another
    /// attach in flight is waited for, not skipped).
    static func shouldAttach(
        handoffPane: TendWatchPaneIdentity?, pane: TendWatchPaneIdentity,
        attached: Bool, inFlight: Bool, slotBusy: Bool, failed: Bool
    ) -> Bool {
        handoffPane == pane && !attached && !inFlight && !slotBusy && !failed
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
    /// waiting on a provider dialog; the focus when it is one, else the
    /// first such participant. Nil when the unit has none.
    static func target(_ work: FleetWork) -> TendHostedAgent? {
        guard work.lane == .needsYou else { return nil }
        let eligible = { (hosted: TendHostedAgent) in hosted.host.local && hosted.pane != nil && isProviderDialog(hosted) }
        if let focus = work.focus, eligible(focus) { return focus }
        return work.agents.first(where: eligible)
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
        beginDialogHandoff(TendDialogHandoff(pane: pane, origin: .action, agentSessionID: hosted.agent.agentSessionID, kind: hosted.agent.kind))
        // Through the window's tabs, as Start opens its agent: pinned and in
        // front. Selecting the pane alone could be put back to the tab in
        // front (Home) before the tab bar followed it.
        agentLauncher.pendingEditor = .pane(pane)
    }

    /// Any waiting agent, from outside the workbench. A provider dialog is
    /// handed off as above. A question in the conversation opens the pane
    /// ready to type and stays there. An agent this Mac cannot type to
    /// opens its page.
    func openWaitingAgent(_ hosted: TendHostedAgent) {
        cancelDialogHandoff()
        typingPane = nil
        guard FleetBlockerAction.canControl(hosted, model: self),
              let pane = TendAgentAttentionCenter.paneIdentity(for: hosted) else {
            agentLauncher.pendingEditor = .agent(hosted.id)
            return
        }
        if TendDialogHandoff.isProviderDialog(hosted) {
            answerProviderDialog(hosted)
        } else {
            typingPane = pane
            agentLauncher.pendingEditor = .pane(pane)
        }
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
        cancelDialogHandoff()
        dialogHandoff = handoff
        dialogHandoffPane = handoff.pane
        // The tab may already be in front (Answer in Agent selects it next).
        if sidebarSelection == .pane(handoff.pane) { dialogHandoff?.markShown() }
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

    /// Every change of the front editor (`sidebarSelection`), not a sample
    /// of it: the agent's tab coming to the front starts the handoff's
    /// clock, and leaving it, even before the first look, ends the handoff.
    func dialogHandoffNavigated() {
        guard let pane = dialogHandoff?.pane else { return }
        if sidebarSelection == .pane(pane) {
            dialogHandoff?.markShown()
        } else if dialogHandoff?.shown == true {
            cancelDialogHandoff()
        }
    }

    /// One look at the agent; true when the handoff is over.
    private func stepDialogHandoff() -> Bool {
        guard var handoff = dialogHandoff else { return true }
        let agent = executionSnapshot.watchPane(id: handoff.pane) == nil ? nil
            : hostedAgents.first { TendAgentAttentionCenter.paneIdentity(for: $0) == handoff.pane }
        let look = handoff.look(at: agent.map {
            TendDialogHandoff.Row(
                sessionID: $0.agent.agentSessionID, kind: $0.agent.kind, state: $0.agent.state,
                notification: $0.agent.lastNotification, prompted: $0.agent.lastPromptAt != nil)
        })
        let step = handoff.observe(look, at: Date())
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
