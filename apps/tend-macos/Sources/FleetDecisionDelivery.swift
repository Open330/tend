// Telling the asker what the person decided about its result. tendd records
// a review's disposition and tells nobody; after that record, the choice or
// the return goes to the agent that filed the result, as its next
// instruction, when it is at its prompt. Everything here goes through the
// checks an answer typed on Home goes through.
import SwiftUI

/// The asking agent the person's words are for: the session and the state it
/// was in, and the pane it was at, when the composer opened.
struct FleetDecisionRecipient: Equatable, Sendable {
    let target: FleetReplyTarget
    let pane: TendWatchPaneIdentity
    let name: String
}

/// Whether the asker can take words now.
enum FleetDecisionReach: Equatable, Sendable {
    case ready(FleetDecisionRecipient)
    /// Why not, for the person.
    case away(String)

    /// What holds for a composer opened at `opened`, as things are `now`:
    /// ready only while it is the same session, pane and state.
    static func current(opened: Self, now: Self) -> Self {
        switch (opened, now) {
        case (.ready, .ready) where opened == now: now
        case (.ready, .ready): .away(FleetDecisionDelivery.movedOn)
        // It may have come free since; the composer said otherwise.
        case (.away, _): opened
        case (.ready, .away): now
        }
    }

    var isReady: Bool {
        if case .ready = self { return true }
        return false
    }
}

/// Who a decision card is about to tell, by name.
struct FleetDecisionAsker: Equatable, Sendable {
    let name: String
    let reach: FleetDecisionReach
}

/// What the person decided about a result.
struct FleetReviewChoice: Equatable, Sendable {
    let disposition: TendReviewDisposition
    /// The asker's option, apart from the person's own words.
    var option: String? = nil
    var note = ""
    var reach: FleetDecisionReach = .away(FleetDecisionDelivery.unseen)

    /// As tendd records it.
    var recordedNote: String? { FleetDecisions.decisionNote(option: option, note: note) }
}

/// What became of telling the asker, kept after its card left Your turn.
struct FleetDecisionOutcome: Identifiable, Equatable, Sendable {
    let id: String
    /// The asker's name, and its agent to open when it is still listed.
    let name: String
    let agentID: String?
    /// What was decided, as the card's title said it.
    let title: String
    /// Why it was not told; nil when it was.
    let problem: String?

    var sent: Bool { problem == nil }

    var text: String {
        guard let problem else { return String(localized: "Recorded and sent to \(name).") }
        return String(localized: "Recorded, but not sent to \(name): \(problem)")
    }

    /// One the asker got says nothing more once there is a newer one; one it
    /// did not get stays until the person closes it.
    static func adding(_ new: Self, to old: [Self]) -> [Self] {
        [new] + old.filter { !$0.sent && $0.id != new.id }.prefix(4)
    }
}

enum FleetDecisionDelivery {
    static var unseen: String { String(localized: "Tend can't see it running.") }
    static var maybeChoice: String { String(localized: "It waits on a choice or a permission of its own.") }
    static var unknown: String { String(localized: "It may have been typed. Open its pane to check.") }
    static var unsubmitted: String { String(localized: "It was typed but not submitted. Open its pane and press Return.") }
    static var movedOn: String { String(localized: "The agent moved on. Open its pane to see where it is.") }

    // MARK: - The message

    static let summaryLimit = 160
    /// tendd's own limit, in bytes: an option is never cut, or two could
    /// read the same.
    static let optionLimit = 512
    static let noteLimit = 2_000

    /// One line for the asking agent, in English (`declinedBody`); nil when
    /// there is nothing to tell it: a plain accept, or a withdrawal.
    static func message(summary: String, choice: FleetReviewChoice) -> String? {
        let result = quoted(summary, limit: summaryLimit)
        let note = oneLine(choice.note, limit: noteLimit)
        switch choice.disposition {
        case .withdrawn:
            return nil
        case .returned:
            let returned = "The person returned your result \(result) for changes"
            return note.isEmpty ? returned + "." : "\(returned): \(note)"
        case .accepted, .acceptIncomplete:
            let option = choice.option.map { quoted($0, limit: optionLimit) }
            guard option != nil || !note.isEmpty else { return nil }
            let decided = option.map { "chose \($0)" } ?? "accepted it"
            let said = note.isEmpty ? "" : " Note: \(note)" + (note.last.map { ".!?…".contains($0) } == true ? "" : ".")
            return "About your result \(result): the person \(decided).\(said) Carry on with that."
        }
    }

    /// The text itself is never changed for the quotes around it, nor its
    /// spaces: `"$HOME"` and `'$HOME'` are two different answers.
    private static func quoted(_ text: String, limit: Int) -> String {
        let line = oneLine(text, limit: limit, keepingSpaces: true)
        return line.contains("\"") ? "“\(line)”" : "\"\(line)\""
    }

    /// `text` on one line: control and line-breaking characters become a
    /// space, invisible formatting goes, and what is past `limit` is cut.
    static func oneLine(_ text: String, limit: Int, keepingSpaces: Bool = false) -> String {
        var scalars = String.UnicodeScalarView()
        for scalar in text.unicodeScalars {
            switch scalar.properties.generalCategory {
            case .control, .lineSeparator, .paragraphSeparator: scalars.append(" ")
            // Joins the parts of one emoji.
            case .format where scalar == "\u{200D}": scalars.append(scalar)
            case .format, .privateUse, .unassigned: continue
            default: scalars.append(scalar)
            }
        }
        let line = keepingSpaces ? String(scalars) : String(scalars).split(separator: " ").joined(separator: " ")
        return line.count > limit ? String(line.prefix(limit - 1)) + "…" : line
    }

    // MARK: - Who may get it

    /// Whether the asker takes words now: at its pane on this Mac, idle at
    /// its prompt by Home's own reply rules, and not in a choice or a
    /// permission request. The same as tendd checks when it types.
    @MainActor
    static func reach(_ hosted: TendHostedAgent?, pane: TendWatchPane?, now: Date = .now) -> FleetDecisionReach {
        guard let hosted else { return .away(unseen) }
        guard let pane, let agent = pane.agent, agent.agentSessionID == hosted.agent.agentSessionID else {
            return .away(String(localized: "It has no terminal Tend can type in."))
        }
        // Only this Mac's results are decided here, and only its own daemon
        // checks the agent as it types.
        guard hosted.host.local else { return .away(String(localized: "It runs on \(hosted.host.alias).")) }
        let current = TendHostedAgent(host: hosted.host, agent: agent, pane: pane.pane)
        if FleetScreenQuestion.isChoice(current) {
            return .away(maybeChoice)
        }
        guard agent.state == "idle", let target = FleetBoard.replyTarget(for: FleetBoard.work(for: current, now: now)) else {
            return .away(agent.state == "working"
                ? String(localized: "It is working.")
                : String(localized: "It is not at its prompt."))
        }
        return .ready(FleetDecisionRecipient(target: target, pane: pane.id, name: FleetBoard.kindName(agent.kind)))
    }

    /// What a failed send means to the person. tendd's refusals say nothing
    /// was typed; anything else past the request may have been.
    static func problem(_ error: Error) -> String {
        guard case TendIPCError.server(let text) = error else {
            if let error = error as? TendIPCError, error.isReconnectable { return error.localizedDescription }
            return unknown
        }
        if text.hasPrefix("target_not_idle") || text.hasPrefix("session mismatch") { return movedOn }
        if text.hasPrefix("send_text failed after") { return unknown }
        return text
    }

    /// What the card calls the asker: its kind while Tend sees it, else what
    /// it called itself.
    static func name(_ decision: FleetDecision, hosted: TendHostedAgent?) -> String {
        if let hosted { return FleetBoard.kindName(hosted.agent.kind) }
        if case .review(let item) = decision.source, let label = item.requestedBy.label {
            let name = oneLine(label, limit: 40)
            if !name.isEmpty { return name }
        }
        return String(localized: "The agent")
    }

    // MARK: - The card's words

    /// What pressing the button does, before it is pressed.
    static func caption(name: String, isReady: Bool, returning: Bool, mayClose: Bool) -> String {
        let told: String
        switch (isReady, returning) {
        case (true, false): told = String(localized: "\(name) gets your choice as its next instruction. Tend itself merges nothing.")
        case (false, false): told = String(localized: "\(name) can't take this now. Tend only records your choice.")
        case (true, true): told = String(localized: "\(name) gets this as its next instruction.")
        case (false, true): told = String(localized: "\(name) can't take this now. Tend only records that you returned it.")
        }
        guard mayClose, !returning else { return told }
        return told + " " + String(localized: "This may close the task.")
    }

    /// tendd closes the task of an accepted result that names one.
    static func mayCloseTask(_ decision: FleetDecision) -> Bool {
        guard case .review(let item) = decision.source else { return false }
        return item.target.work?.isEmpty == false
    }

    /// tendd's reason says no patch was tied to the result at all, rather
    /// than that a part of one is missing.
    static func hasNoPatch(_ issue: String) -> Bool { issue.hasPrefix("No bound patch.") }
}

// MARK: - Sending

extension AppModel {
    /// Types `text` into the agent it was written for, after checking that
    /// the same session is still at its pane, at the same question. Returns
    /// the pane it went to.
    @discardableResult
    func sendWords(_ text: String, to target: FleetReplyTarget) async throws -> TendWatchPane {
        guard let hosted = hostedAgent(id: target.agentID),
              let paneID = TendAgentAttentionCenter.paneIdentity(for: hosted),
              let current = executionSnapshot.watchPane(id: paneID),
              target.matches(current.agent) else {
            throw TendIPCError.server(FleetDecisionDelivery.movedOn)
        }
        if let blocker = TendNotificationActions.replyBlocker(current) { throw TendIPCError.server(blocker) }
        try await client.sendFleetPrompt(host: current.host, pane: current.pane, text: text)
        return current
    }

    func decisionReach(agentID: String?) -> FleetDecisionReach {
        let hosted = agentID.flatMap(hostedAgent(id:))
        let pane = hosted.flatMap(TendAgentAttentionCenter.paneIdentity(for:)).flatMap { executionSnapshot.watchPane(id: $0) }
        return FleetDecisionDelivery.reach(hosted, pane: pane)
    }

    func decisionAsker(_ decision: FleetDecision) -> FleetDecisionAsker {
        FleetDecisionAsker(
            name: FleetDecisionDelivery.name(decision, hosted: decision.askerAgentID.flatMap(hostedAgent(id:))),
            reach: decisionReach(agentID: decision.askerAgentID)
        )
    }

    /// Tells the asker, if it is still as it was when the composer opened.
    /// Its screen is read first: a dialog its state does not tell of must
    /// not take the words. tendd then checks the session and the state
    /// again, with the pane held, as it types.
    func tellAsker(_ text: String, _ recipient: FleetDecisionRecipient) async throws {
        func check() throws {
            switch FleetDecisionReach.current(opened: .ready(recipient), now: decisionReach(agentID: recipient.target.agentID)) {
            case .ready: return
            case .away(let reason): throw TendIPCError.server(reason)
            }
        }
        try check()
        guard let pane = executionSnapshot.watchPane(id: recipient.pane) else {
            throw TendIPCError.server(FleetDecisionDelivery.movedOn)
        }
        let screen = try await client.captureFleetPane(host: pane.host, pane: pane.pane)
        guard let shown = screen.screenText, !shown.isEmpty else {
            throw TendIPCError.server(String(localized: "Tend could not read its screen."))
        }
        guard !FleetChoiceDialog.blocksWords(shown) else {
            throw TendIPCError.server(FleetDecisionDelivery.maybeChoice)
        }
        try check()
        let submitted: Bool
        do {
            submitted = try await client.sendIfAtPrompt(pane: pane.pane, session: recipient.target.sessionID, text: text)
        } catch {
            throw TendIPCError.server(FleetDecisionDelivery.problem(error))
        }
        guard submitted else { throw TendIPCError.server(FleetDecisionDelivery.unsubmitted) }
    }
}

// MARK: - Afterwards

/// Whether the asker was told, on Home, the Review sheet and the task's page.
struct FleetDecisionOutcomes: View {
    @ObservedObject var feed: FleetDecisionFeed
    /// Only these askers' outcomes; nil for all.
    var agentIDs: Set<String>? = nil
    var inset: CGFloat = 18
    /// Opens the asker, when it is still there.
    let open: (String) -> (() -> Void)?
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        let shown = feed.outcomes.filter { outcome in
            agentIDs.map { ids in outcome.agentID.map(ids.contains) ?? false } ?? true
        }
        if !shown.isEmpty {
            VStack(alignment: .leading, spacing: 6) {
                ForEach(shown) { row($0) }
            }
            .padding(.horizontal, inset)
            .padding(.vertical, inset > 0 ? 8 : 0)
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityIdentifier("tend.decision.outcomes")
        }
    }

    private func row(_ outcome: FleetDecisionOutcome) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Label {
                VStack(alignment: .leading, spacing: 1) {
                    Text(verbatim: outcome.text)
                        .foregroundStyle(TendInk.label(colorScheme))
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                    Text(verbatim: outcome.title)
                        .font(TendType.meta)
                        .foregroundStyle(TendInk.secondary(colorScheme))
                        .lineLimit(1)
                }
            } icon: {
                Image(systemName: outcome.sent ? "checkmark.circle.fill" : "exclamationmark.circle.fill")
                    .foregroundStyle(TendInk.state(outcome.sent ? .green : .orange, colorScheme))
            }
            .font(TendType.detail)
            Spacer(minLength: 8)
            if let agentID = outcome.agentID, let open = open(agentID) {
                Button("Open Agent", action: open)
                    .buttonStyle(.tendSecondary)
                    .controlSize(.small)
            }
            Button { feed.dismissOutcome(outcome.id) } label: { Image(systemName: "xmark") }
                .buttonStyle(.tendGhost)
                .controlSize(.small)
                .help("Dismiss")
                .accessibilityLabel(Text("Dismiss"))
        }
    }
}
