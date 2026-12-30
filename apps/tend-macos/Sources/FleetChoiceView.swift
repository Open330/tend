// The choice an agent is waiting on, answered from Home: the question and
// options read off its screen, an option sent by its number, or the
// person's own words through a "Type something" option.
import AppKit
import SwiftUI

/// What an agent waiting on the person takes, decided by what is on its
/// screen rather than by its reported state alone: a numbered choice gets
/// option buttons; otherwise `fallback` (the answer field) is shown.
struct FleetChoicePanel<Fallback: View>: View {
    @ObservedObject var model: AppModel
    let hosted: TendHostedAgent
    /// What someone else read as the question on that screen; the panel
    /// reads its dialog again when it changes.
    let screenLine: String?
    /// The agent's live terminal is on screen right below.
    let showsTerminal: Bool
    /// Told of every dialog read here, and of a screen without one.
    let onRead: (FleetChoiceDialog?) -> Void
    @ViewBuilder var fallback: () -> Fallback

    @State private var dialog: FleetChoiceDialog?
    /// Who and where the dialog was read from: the pane and the agent's
    /// session at that wait. Input goes only to that pane while it still
    /// holds them.
    @State private var seen: Seen?
    @State private var loading = false
    @State private var ownWords = ""
    @State private var multiSelection: Set<Int> = []
    @State private var selectionFor: Fingerprint?
    /// The question the own words were written for; set when typing starts.
    @State private var ownWordsFor: Fingerprint?
    @State private var error: String?
    /// Sends outlive the panel: closing and reopening it shows the one in
    /// flight and cannot start a second.
    @ObservedObject private var sends = FleetChoiceSends.shared

    private var sending: Bool { sends.isPending(hosted.id) }

    /// The dialog on screen, as the person sees it, from that pane and wait.
    struct Fingerprint: Equatable, Sendable {
        let seen: Seen
        let question: String
        let options: [FleetChoiceDialog.Option]
        let multiple: Bool
    }

    private var fingerprint: Fingerprint? {
        guard let dialog, let seen else { return nil }
        return Fingerprint(seen: seen, question: dialog.question, options: dialog.options.map(\.definition), multiple: dialog.isMultipleSelection)
    }

    /// Own words written for a question that is no longer the one shown.
    private var ownWordsAreStale: Bool {
        !ownWords.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && ownWordsFor != fingerprint
    }

    init(model: AppModel, hosted: TendHostedAgent, screenLine: String? = nil, showsTerminal: Bool = false, onRead: @escaping (FleetChoiceDialog?) -> Void = { _ in }, @ViewBuilder fallback: @escaping () -> Fallback) {
        self.model = model
        self.hosted = hosted
        self.screenLine = screenLine
        self.showsTerminal = showsTerminal
        self.onRead = onRead
        self.fallback = fallback
    }

    /// Which body shows depends on what was read, never on a read being in
    /// flight: swapping bodies mid-read cancelled the read, and the
    /// cancellation showed as an error and started the read over.
    var body: some View {
        if Self.providerWait(hosted) {
            // The request tendd holds for this agent, or, when it holds
            // none, the agent's own dialog on its screen.
            FleetProviderPermissionPanel(model: model, hosted: hosted) {
                VStack(alignment: .leading, spacing: 0) {
                    if dialog != nil || error != nil { choiceBody }
                }
                .task(id: readKey) { await load() }
            }
        } else {
            paneChoice
        }
    }

    static func providerWait(_ hosted: TendHostedAgent) -> Bool {
        // A question Claude asks has choices on its screen, never a card.
        if let note = hosted.agent.currentNotice,
           note.hasPrefix("Claude asks: ") || note == "waiting on AskUserQuestion" { return false }
        if hosted.pane?.workID?.hasPrefix("TASK-") == true, hosted.agent.awaitingReply == nil {
            return true
        }
        guard let message = hosted.agent.lastNotification else { return false }
        return message.hasPrefix("Open the agent to answer")
            || message == "Provider permission requested"
            || message.hasPrefix("Claude approval required:")
            || message.hasPrefix("codex permission:")
    }

    private var paneChoice: some View {
        Group {
            if dialog != nil || hosted.agent.state == "waiting_choice" {
                choiceBody
            } else {
                // Nothing to pick on screen: the agent takes typed words.
                fallback()
            }
        }
        .task(id: readKey) { await load() }
    }

    private var readKey: [String?] { [hosted.agent.stateEnteredAt, hosted.agent.lastNotification, screenLine] }

    /// A permission too long to repeat here, with no terminal below to read
    /// it in: nothing to press without having seen what it allows.
    private var isUnseenRequest: Bool {
        dialog?.before != nil && Self.providerWait(hosted) && !showsTerminal
    }

    private var choiceBody: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(dialog?.isMultipleSelection == true ? "Pick your answers" : "Pick an answer")
                    .font(TendType.label.weight(.semibold))
                    .foregroundStyle(.orange)
                Spacer()
                if loading { ProgressView().controlSize(.small) }
                Button {
                    Task { await load() }
                } label: {
                    Image(systemName: "arrow.clockwise")
                }
                .buttonStyle(.tendGhost)
                .help("Read the screen again")
                .disabled(loading || sending)
            }
            if let dialog, isUnseenRequest {
                Text(verbatim: FleetScreenQuestion.line(dialog))
                    .font(TendType.section)
                    .fixedSize(horizontal: false, vertical: true)
                Text("The request is too long to show here. Answer in its terminal.")
                    .font(TendType.body)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            } else if let dialog {
                if dialog.before != nil, Self.providerWait(hosted) {
                    Text("The whole request is in its terminal below.")
                        .font(TendType.meta)
                        .foregroundStyle(.secondary)
                }
                Text(dialog.question)
                    .font(TendType.section)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
                // The buttons of a question that just appeared, or replaced
                // another, take no click for a moment.
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(dialog.options.filter { !$0.takesText && (!dialog.isMultipleSelection || $0.isChecked != nil) }) { option in
                        Button {
                            if dialog.isMultipleSelection {
                                if !multiSelection.insert(option.number).inserted {
                                    multiSelection.remove(option.number)
                                }
                            } else {
                                choose(option, words: nil)
                            }
                        } label: {
                            HStack(alignment: .firstTextBaseline, spacing: 8) {
                                if dialog.isMultipleSelection {
                                    Image(systemName: multiSelection.contains(option.number) ? "checkmark.square.fill" : "square")
                                        .foregroundStyle(multiSelection.contains(option.number) ? Color.accentColor : Color.secondary)
                                        .accessibilityHidden(true)
                                }
                                Text("\(option.number)")
                                    .font(TendType.label.weight(.semibold).monospacedDigit())
                                    .frame(width: 18, height: 18)
                                    .background(Color.accentColor.opacity(0.15), in: Circle())
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(option.label)
                                        .font(TendType.body.weight(.medium))
                                        .multilineTextAlignment(.leading)
                                    if let detail = option.detail {
                                        Text(detail)
                                            .font(TendType.meta)
                                            .foregroundStyle(.secondary)
                                            .multilineTextAlignment(.leading)
                                    }
                                }
                                // A long option wraps to its full height.
                                .fixedSize(horizontal: false, vertical: true)
                                .frame(maxWidth: .infinity, alignment: .leading)
                            }
                            .padding(8)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityAddTraits(dialog.isMultipleSelection && multiSelection.contains(option.number) ? .isSelected : [])
                        .background((dialog.isMultipleSelection && multiSelection.contains(option.number) ? Color.accentColor : Color.secondary).opacity(0.12), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        .disabled(sending)
                    }
                }
                .modifier(FleetSettles(id: fingerprint))
                if dialog.isMultipleSelection {
                    HStack {
                        Text("\(multiSelection.count) selected")
                            .font(TendType.meta)
                            .foregroundStyle(.secondary)
                        Spacer()
                        Button("Send selections") { performChoice(option: nil, words: nil, selection: multiSelection) }
                            .buttonStyle(.tendPrimary)
                            .disabled(sending || loading || multiSelection.isEmpty || selectionFor != fingerprint)
                            .modifier(FleetSettles(id: fingerprint))
                    }
                }
                if !dialog.isMultipleSelection, let typed = dialog.options.first(where: \.takesText) {
                    if ownWordsAreStale {
                        VStack(alignment: .leading, spacing: 6) {
                            Label("Written for an earlier question. It was not sent.", systemImage: "exclamationmark.triangle.fill")
                                .font(TendType.meta)
                                .foregroundStyle(.orange)
                            HStack(spacing: 8) {
                                Button("Use for This Question") { ownWordsFor = fingerprint }
                                    .buttonStyle(.tendSecondary)
                                    .controlSize(.small)
                                Button("Discard", role: .destructive) {
                                    ownWords = ""
                                    ownWordsFor = nil
                                }
                                .buttonStyle(.tendGhost)
                                .controlSize(.small)
                            }
                            .disabled(sending)
                        }
                    }
                    HStack(alignment: .bottom, spacing: 8) {
                        TextField("Your own answer", text: Binding(
                            get: { ownWords },
                            set: { text in
                                ownWords = text
                                if text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                                    ownWordsFor = nil
                                } else if ownWordsFor == nil {
                                    ownWordsFor = fingerprint
                                }
                            }
                        ), axis: .vertical)
                            .textFieldStyle(.roundedBorder)
                            .lineLimit(1...5)
                            .disabled(sending)
                        Button("Answer") { choose(typed, words: ownWords) }
                            .buttonStyle(.tendPrimary)
                            .disabled(sending || ownWordsAreStale || ownWords.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }
            }
            if dialog == nil, !loading, error == nil {
                Text("Its choices cannot be shown as buttons here. Answer in its terminal.")
                    .font(TendType.body)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if sending {
                ProgressView().controlSize(.small)
            } else if let error {
                Label(error, systemImage: "exclamationmark.circle.fill")
                    .font(TendType.meta)
                    .foregroundStyle(.red)
            } else if let outcome = sends.outcome(hosted.id) {
                Label(outcome.message, systemImage: outcome.succeeded ? "checkmark.circle.fill" : "exclamationmark.circle.fill")
                    .font(TendType.meta)
                    .foregroundStyle(outcome.succeeded ? Color.green : Color.red)
            }
        }
    }

    struct Seen: Equatable, Sendable {
        let pane: TendWatchPaneIdentity
        let target: FleetReplyTarget
    }

    private func capture(host: TendFleetHostIdentity, pane: TendPaneInfo) async throws -> FleetChoiceDialog? {
        let capture = try await model.client.captureFleetPane(host: host, pane: pane)
        return capture.screenText.flatMap(FleetChoiceDialog.open)
    }

    /// The pane the dialog was read from, as it is now; throws unless it
    /// still holds the same agent session at the same wait.
    private func live(_ seen: Seen) throws -> TendWatchPane {
        guard let current = model.executionSnapshot.watchPane(id: seen.pane),
              seen.target.matches(current.agent),
              ["waiting_choice", "waiting_input"].contains(current.agent?.state ?? "") else {
            throw TendIPCError.server(String(localized: "The agent moved on. Open its pane to see where it is."))
        }
        return current
    }

    private func load() async {
        loading = true
        defer { loading = false }
        do {
            guard let pane = hosted.pane, let paneID = TendAgentAttentionCenter.paneIdentity(for: hosted) else {
                dialog = nil
                seen = nil
                return
            }
            // Taken before the read, so a wait that ends during it shows up
            // as a mismatch when choosing.
            let target = FleetReplyTarget(kind: .answer, agent: hosted)
            let read = try await capture(host: hosted.host, pane: pane)
            guard !Task.isCancelled else { return }
            seen = read == nil ? nil : Seen(pane: paneID, target: target)
            show(read)
            error = nil
        } catch {
            // A read cut short (the agent moved on, the view went away) is
            // not something the person has to act on.
            if Self.isCancellation(error) || Task.isCancelled { return }
            self.error = error.localizedDescription
        }
    }

    /// Refreshes keep an unsent draft for the same question; a new question
    /// starts from its own screen checks.
    private func show(_ read: FleetChoiceDialog?) {
        dialog = read
        onRead(read)
        if selectionFor != fingerprint {
            multiSelection = read?.checkedNumbers ?? []
            selectionFor = fingerprint
        }
    }

    static func isCancellation(_ error: Error) -> Bool {
        if error is CancellationError { return true }
        if let url = error as? URLError, url.code == .cancelled { return true }
        return (error as NSError).domain == NSCocoaErrorDomain && (error as NSError).code == NSUserCancelledError
    }

    /// Moves the dialog's cursor to the option with the arrow keys and
    /// presses Enter. Before any key, the pane the dialog was read from must
    /// still hold the same agent session at the same wait, and a fresh read
    /// must show the same question and the same options (labels and
    /// descriptions; only the cursor may differ); the pane is checked again
    /// after that read, right before input. For "Type something", the
    /// person's words are typed on that row and submitted. Then the screen
    /// is read once more: a question still there means it did not go through.
    private func choose(_ option: FleetChoiceDialog.Option, words: String?) {
        performChoice(option: option, words: words, selection: nil)
    }

    private func performChoice(option: FleetChoiceDialog.Option?, words: String?, selection: Set<Int>?) {
        guard let shown = dialog, let seen, let fingerprint else { return }
        // Own words go only to the question they were written for.
        if words != nil, ownWordsFor != fingerprint { return }
        if selection != nil, selectionFor != fingerprint { return }
        // One choice per agent at a time, wherever it was started from.
        let agentID = hosted.id
        guard sends.begin(agentID) else { return }
        error = nil
        Task {
            do {
                var target = try live(seen)
                let current = try await capture(host: target.host, pane: target.pane)
                guard let current, current.isSameQuestion(as: shown) else {
                    show(current)
                    throw TendIPCError.server(String(localized: "The question on screen changed. Check it again before choosing."))
                }
                target = try live(seen)
                if let selection {
                    guard let keys = current.keys(selecting: selection), keys.count <= 32 else {
                        throw TendIPCError.server(String(localized: "Tend could not prepare these selections. Open the pane to answer."))
                    }
                    // One operation for the complete delta and final Enter.
                    try await model.client.sendFleetKeys(host: target.host, pane: target.pane, keys: keys)
                } else if let option {
                    guard let moves = current.moves(to: option.number) else {
                        throw TendIPCError.server(String(localized: "Tend could not tell which option is selected. Open the pane to choose."))
                    }
                    if let words = words?.trimmingCharacters(in: .whitespacesAndNewlines), !words.isEmpty {
                        if !moves.isEmpty {
                            try await model.client.sendFleetKeys(host: target.host, pane: target.pane, keys: moves)
                            try await Task.sleep(nanoseconds: 200_000_000)
                            target = try live(seen)
                        }
                        try await model.client.sendFleetPrompt(host: target.host, pane: target.pane, text: words, submit: true)
                        ownWords = ""
                    } else {
                        try await model.client.sendFleetKeys(host: target.host, pane: target.pane, keys: moves + ["enter"])
                    }
                }
                try await Task.sleep(nanoseconds: 900_000_000)
                let after = try? await capture(host: target.host, pane: target.pane)
                if let after, after.isSameQuestion(as: shown) {
                    show(after)
                    throw TendIPCError.server(String(localized: "The choice did not go through; the question is still on screen. Open the pane to answer."))
                }
                show(after)
                ownWordsFor = nil
                let message: String
                if let selection {
                    message = String(localized: "Sent \(selection.count) selected options.")
                } else if let option {
                    message = String(localized: "Chose \(option.number). \(option.label)")
                } else { message = "" }
                // tendd records what was chosen (and any own words).
                let typed = words?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                let chosen = selection.map { numbers in
                    shown.options.filter { numbers.contains($0.number) }.map { "\($0.number). \($0.label)" }.joined(separator: "\n")
                } ?? message
                model.recordHomeAnswer(hosted, question: shown.question, answer: typed.isEmpty ? chosen : "\(chosen)\n\(typed)")
                sends.finish(agentID, .init(succeeded: true, message: message))
            } catch {
                sends.finish(agentID, Self.isCancellation(error) ? nil : .init(succeeded: false, message: error.localizedDescription))
            }
        }
    }
}

/// Another agent in the same unit that waits on the person: who it is, what
/// it asks, and its own answer, so one unit with several asking agents does
/// not hide all but the first.
struct FleetProviderPermissionPanel<Screen: View>: View {
    let model: AppModel
    let hosted: TendHostedAgent
    /// Shown while tendd holds no request of this agent.
    @ViewBuilder let onScreen: () -> Screen
    @State private var approvals: [TendProviderApproval] = []
    @State private var resolved: Set<String> = []
    @State private var sending: Set<String> = []
    @State private var problem: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(approvals.filter { !resolved.contains($0.id) }) { approval in
                Label("Permission requested", systemImage: "hand.raised")
                    .font(TendType.label.weight(.semibold))
                DisclosureGroup {
                    Text(verbatim: approval.detail)
                        .font(TendType.detail.monospaced())
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                } label: { Text(verbatim: approval.tool) }
                HStack {
                    Button("Allow once") { Task { await resolve(approval, choice: .allowOnce) } }
                        .buttonStyle(.tendPrimary)
                    Button("Deny") { Task { await resolve(approval, choice: .deny) } }
                        .buttonStyle(.tendSecondary)
                }
                .disabled(sending.contains(approval.id))
                // Answering one moves the next under the pointer.
                .modifier(FleetSettles(id: approvals.map(\.id).filter { !resolved.contains($0) }))
            }
            if let problem {
                Text(problem).font(TendType.detail).foregroundStyle(.secondary)
            } else if approvals.contains(where: { resolved.contains($0.id) }) {
                Text("Sent to the agent.").font(TendType.detail).foregroundStyle(.secondary)
            }
            if approvals.isEmpty { onScreen() }
        }
        .task(id: hosted.id) {
            guard hosted.host.local else { return }
            while !Task.isCancelled {
                if let queue = try? await model.client.decisionQueue() {
                    approvals = queue.items.flatMap { item -> [TendProviderApproval] in
                        guard case .agentWaiting(let waiting) = item,
                              waiting.sessionID == hosted.agent.agentSessionID else { return [] }
                        return waiting.providerApprovals ?? []
                    }
                } else {
                    approvals = []
                }
                try? await Task.sleep(for: .seconds(2))
            }
        }
    }

    private func resolve(_ approval: TendProviderApproval, choice: TendProviderApproval.Choice) async {
        guard sending.insert(approval.id).inserted else { return }
        defer { sending.remove(approval.id) }
        do {
            try await model.client.resolvePermission(approval, choice: choice)
            resolved.insert(approval.id)
            problem = nil
        } catch {
            problem = error.localizedDescription
        }
    }
}

struct FleetWaitingAgent<Answer: View>: View {
    @ObservedObject var model: AppModel
    let hosted: TendHostedAgent
    let open: (TendHostedAgent) -> Void
    @ViewBuilder var answer: () -> Answer

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                AgentStatusTag(status: hosted.agent.status, showsLabel: false)
                TendAgentLogo(kind: hosted.agent.kind, size: 15)
                Text(FleetBoard.owner(hosted))
                    .font(TendType.body.weight(.medium))
            }
            Text(FleetBoard.question(for: hosted.agent, now: .now))
                .font(TendType.body)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
            FleetAskedContext(agent: hosted.agent)
            if FleetBlockerAction.canControl(hosted, model: model)
                   || (model.isConnected && hosted.host.local && FleetChoicePanel<Answer>.providerWait(hosted)),
               hosted.pane != nil || FleetChoicePanel<Answer>.providerWait(hosted),
               ["waiting_input", "waiting_choice"].contains(hosted.agent.state) {
                FleetChoicePanel(model: model, hosted: hosted, fallback: answer)
                    .id(hosted.id)
            } else if FleetBlockerAction.canControl(hosted, model: model) {
                answer()
            }
            FleetBlockerAction(model: model, hosted: hosted, open: open)
        }
        .padding(10)
        .background(Color.orange.opacity(0.07), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }
}

/// Open the exact live pane when this Mac can control it. A snapshot from
/// an observe-only host still carries a usable address for another client.
struct FleetBlockerAction: View {
    @ObservedObject var model: AppModel
    let hosted: TendHostedAgent
    let open: (TendHostedAgent) -> Void
    @State private var copiedTarget: String?

    @MainActor
    static func canControl(_ hosted: TendHostedAgent, model: AppModel) -> Bool {
        guard model.isConnected,
              let id = TendAgentAttentionCenter.paneIdentity(for: hosted),
              let live = model.executionSnapshot.watchPane(id: id),
              live.agent?.agentSessionID == hosted.agent.agentSessionID else { return false }
        return TendNotificationActions.replyBlocker(live) == nil
    }

    var body: some View {
        let agent = hosted.agent
        let status = agent.status
        let isWaiting = ["waiting_input", "waiting_choice"].contains(agent.state)
        let providerPrompt = isWaiting && FleetChoicePanel<EmptyView>.providerWait(hosted)
        let note = isWaiting ? agent.lastNotification ?? "" : ""
        let handoff = BlockerHandoff(
            state: agent.state, status: status.isLimited ? "limited" : agent.awaitingReply == nil ? nil : "asked",
            note: note, providerPrompt: providerPrompt
        )
        VStack(alignment: .leading, spacing: 6) {
            Text(handoff.instruction).font(TendType.meta)
            if Self.canControl(hosted, model: model) {
                if status.isLimited {
                    TendAgentPrimaryActionButton(model: model, target: TendAgentActionTarget(hosted))
                }
                if TendDialogHandoff.isProviderDialog(hosted) {
                    // The provider draws this dialog in its terminal: go
                    // there typing, and back to the task once it is
                    // answered (C9-B).
                    Button("Answer in Agent") { model.answerProviderDialog(hosted) }
                        .buttonStyle(.tendPrimary)
                        .help("Open the agent's terminal at the dialog, ready to type; Tend returns to the task when it is answered")
                        .accessibilityIdentifier("tend.task.answerDialog")
                } else {
                    Button("Open Pane") { open(hosted) }
                        .buttonStyle(.tendSecondary)
                        .help("Press Type Here there to answer in its terminal")
                }
            } else if hosted.pane == nil, hosted.host.local, model.isConnected {
                Button("Open Agent") { open(hosted) }
                    .buttonStyle(.tendSecondary)
            } else if let address = BlockerHandoff.target(
                hosted.host.alias, agent.agentSessionID, hosted.pane?.endpointSocket ?? agent.tmuxSocket,
                hosted.pane?.paneID ?? agent.pane
            ) {
                Text("Use a terminal on the target host.")
                    .font(TendType.meta)
                    .foregroundStyle(.secondary)
                Text(verbatim: address)
                    .font(TendType.meta.monospaced())
                    .textSelection(.enabled)
                Button(copiedTarget == address ? "Target Copied" : "Copy Target") {
                    NSPasteboard.general.clearContents()
                    if NSPasteboard.general.setString(address, forType: .string) { copiedTarget = address }
                }
                .buttonStyle(.tendSecondary)
            }
        }
    }
}

/// Choices being sent, by agent, kept outside any one panel: a panel closed
/// and reopened mid-send shows the send in flight, and no second choice
/// starts for that agent until the first one ends.
@MainActor
final class FleetChoiceSends: ObservableObject {
    static let shared = FleetChoiceSends()

    struct Outcome: Equatable {
        let succeeded: Bool
        let message: String
    }

    @Published private var pending: Set<String> = []
    @Published private var outcomes: [String: Outcome] = [:]

    func isPending(_ agentID: String) -> Bool { pending.contains(agentID) }
    func outcome(_ agentID: String) -> Outcome? { outcomes[agentID] }

    /// Starts a send for the agent; false when one is already in flight.
    func begin(_ agentID: String) -> Bool {
        guard !pending.contains(agentID) else { return false }
        pending.insert(agentID)
        outcomes[agentID] = nil
        return true
    }

    func finish(_ agentID: String, _ outcome: Outcome?) {
        pending.remove(agentID)
        outcomes[agentID] = outcome
    }
}
