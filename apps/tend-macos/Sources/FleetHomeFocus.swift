// Home's first screen: what waits for the person on the left, and the one
// being answered on the right, with its question, its choices as buttons and
// its terminal. Everything else the board has (projects, folds, triage,
// planned work) is one step away in the "Board" layout.
import SwiftUI

/// The question on a waiting agent's screen, for agents whose own notice
/// only says that they wait.
enum FleetScreenQuestion {
    /// Read once per wait: the agent and when it began to wait.
    static func key(_ hosted: TendHostedAgent) -> String {
        "\(hosted.id)|\(hosted.agent.agentSessionID)|\(hosted.agent.stateEnteredAt ?? "")"
    }

    /// The notice names no question: "waiting on AskUserQuestion",
    /// "codex permission: shell".
    static func isMissing(_ hosted: TendHostedAgent) -> Bool {
        guard ["waiting_input", "waiting_choice"].contains(hosted.agent.state) else { return false }
        if case .asked = hosted.agent.status { return false }
        guard let note = hosted.agent.lastNotification, !note.isEmpty else { return true }
        return FleetBoard.isGenericNotice(note) || note.hasPrefix("codex permission:")
    }

    /// One line of a dialog: its question, and the command it is about.
    static func line(_ dialog: FleetChoiceDialog) -> String {
        let lines = dialog.question.components(separatedBy: "\n")
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty && !$0.hasPrefix("☐") && !$0.hasPrefix("☒") }
        guard let asked = lines.last(where: { $0.hasSuffix("?") }) ?? lines.last else { return dialog.question }
        let question = asked.hasPrefix("? ") ? String(asked.dropFirst(2)) : asked
        guard let command = lines.first(where: { $0.hasPrefix("$ ") }), command != asked else { return question }
        return "\(question) \(command.dropFirst(2))"
    }
}

@MainActor
final class FleetScreenQuestions: ObservableObject {
    /// By `FleetScreenQuestion.key`; "" when the screen showed no choice.
    @Published private(set) var lines: [String: String] = [:]

    func line(for hosted: TendHostedAgent?) -> String? {
        guard let hosted, let line = lines[FleetScreenQuestion.key(hosted)], !line.isEmpty else { return nil }
        return line
    }

    /// Reads the screens that have not been read for this wait, one at a
    /// time. A failed read is tried again the next time the list changes.
    func load(_ agents: [TendHostedAgent], client: TendIPCClient) async {
        let live = Set(agents.map(FleetScreenQuestion.key))
        if lines.keys.contains(where: { !live.contains($0) }) { lines = lines.filter { live.contains($0.key) } }
        for hosted in agents where FleetScreenQuestion.isMissing(hosted) {
            let key = FleetScreenQuestion.key(hosted)
            guard lines[key] == nil, let pane = hosted.pane else { continue }
            guard let capture = try? await client.captureFleetPane(host: hosted.host, pane: pane), !Task.isCancelled else {
                if Task.isCancelled { return }
                continue
            }
            lines[key] = capture.screenText.flatMap(FleetChoiceDialog.parse).map(FleetScreenQuestion.line) ?? ""
        }
    }
}

/// Which item the right side shows, and what happens to it when it is
/// answered.
enum FleetFocusSelection {
    /// The item to show after the waiting list changed. `current` stays while
    /// it still waits, while the person types to it, and when it is not from
    /// this list (a unit picked under Working or Finished). Otherwise the
    /// item after it in the old order, else the first.
    static func next(current: String?, old: [String], new: [String], typing: Bool) -> String? {
        guard let current else { return new.first }
        if new.contains(current) || typing { return current }
        guard let index = old.firstIndex(of: current) else { return current }
        let present = Set(new)
        return old[(index + 1)...].first(where: present.contains) ?? new.first
    }

    /// The item the Next button goes to; nil when there is no other.
    static func following(_ current: String?, in ids: [String]) -> String? {
        guard let current, let index = ids.firstIndex(of: current) else { return ids.first }
        return ids.count < 2 ? nil : ids[(index + 1) % ids.count]
    }
}

/// The attached terminal of the shown agent. Ends its session when another
/// agent is shown or Home goes away, as the pane's own tab does.
@MainActor
final class FleetPaneAttachment: ObservableObject {
    @Published private(set) var sessionID: String?
    @Published private(set) var isAttaching = false
    @Published private(set) var problem: String?
    private var task: Task<Void, Never>?

    var isActive: Bool { sessionID != nil || isAttaching }

    func attach(_ pane: TendWatchPane, model: AppModel) {
        guard !isActive, !model.isAttachingPane else { return }
        isAttaching = true
        problem = nil
        task = Task {
            let session = await model.attach(pane: pane, selectShell: false)
            if Task.isCancelled {
                // Closed mid-attach: the session tendd just made is ours to end.
                if let session { Self.end(session.id, model: model) }
                return
            }
            isAttaching = false
            task = nil
            sessionID = session?.id
            if session == nil { problem = model.attachError ?? String(localized: "Could not open the agent's terminal.") }
        }
    }

    func stop(model: AppModel) {
        task?.cancel()
        task = nil
        isAttaching = false
        problem = nil
        guard let id = sessionID else { return }
        sessionID = nil
        Self.end(id, model: model)
    }

    /// The session ended by itself.
    func exited(model: AppModel) {
        sessionID = nil
        Task { await model.refresh() }
    }

    private static func end(_ id: String, model: AppModel) {
        Task {
            do {
                try await model.client.terminateSession(id: id)
            } catch {
                model.reportAgentActionError(String(localized: "Could not detach Live Pane: \(error.localizedDescription)"))
            }
            await model.refresh()
        }
    }
}

struct FleetFocusHome<DecisionDetail: View, Inspector: View, Reply: View>: View {
    /// Not observed, as in `FleetHomeView`: only the shown agent's side
    /// (`FleetFocusAnswer`) redraws with the model.
    let model: AppModel
    /// What waits for the person, the longest wait first.
    let items: [FleetTurnItem]
    /// Why the list may be incomplete.
    let note: String?
    let running: [FleetWork]
    let runningNumber: Int
    let finished: [FleetWork]
    let finishedNumber: Int
    /// Items only the board shows: set aside, notes, planned, queued.
    let elsewhere: Int
    @Binding var selectedID: String?
    let showBoard: () -> Void
    let open: (TendHostedAgent) -> Void
    let later: (String) -> FleetLaterMenu?
    @ViewBuilder let decisionDetail: (FleetDecision) -> DecisionDetail
    @ViewBuilder let inspector: (FleetWork) -> Inspector
    @ViewBuilder let reply: (FleetWork) -> Reply

    @StateObject private var questions = FleetScreenQuestions()
    @StateObject private var attachment = FleetPaneAttachment()
    @State private var lastIDs: [String] = []
    @State private var showsRunning = false
    @State private var showsFinished = false
    /// Task details instead of the answer, for the item with this id.
    @State private var detailsFor: String?
    /// The list moved on by itself: nothing on the right takes a click for a
    /// moment, so a click meant for the last question cannot answer the next.
    @State private var settling = false
    @Environment(\.colorScheme) private var colorScheme

    private var ids: [String] { items.map(\.id) }

    private var shownID: String? {
        if let selectedID, ids.contains(selectedID) || (running + finished).contains(where: { $0.id == selectedID }) {
            return selectedID
        }
        return ids.first
    }

    private var waitingAgents: [TendHostedAgent] {
        items.compactMap { if case .work(let work) = $0 { work.focus } else { nil } }
    }

    var body: some View {
        GeometryReader { geometry in
            HStack(spacing: 0) {
                sidebar
                    .frame(width: min(360, max(260, geometry.size.width * 0.32)))
                Divider()
                detail
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .onAppear {
            lastIDs = ids
            if shownID != selectedID { selectedID = shownID }
        }
        .onChange(of: ids) { ids in
            let shown = selectedID ?? lastIDs.first
            let next = FleetFocusSelection.next(current: shown, old: lastIDs, new: ids, typing: attachment.isActive)
            lastIDs = ids
            guard next != selectedID else { return }
            let moved = shown != nil && next != shown
            selectedID = next
            if moved { settle() }
        }
        .onChange(of: selectedID) { _ in
            attachment.stop(model: model)
            detailsFor = nil
        }
        .onDisappear { attachment.stop(model: model) }
        .task(id: waitingAgents.map(FleetScreenQuestion.key)) {
            await questions.load(waitingAgents, client: model.client)
        }
    }

    private func settle() {
        settling = true
        Task {
            try? await Task.sleep(for: .seconds(1))
            settling = false
        }
    }

    // MARK: - List

    private var sidebar: some View {
        VStack(spacing: 0) {
            ScrollView {
                LazyVStack(spacing: 0) {
                    if let note {
                        Label(note, systemImage: "exclamationmark.circle")
                            .font(TendType.meta)
                            .foregroundStyle(TendInk.state(.orange, colorScheme))
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(12)
                    }
                    ForEach(items) { item in
                        row(item)
                        Divider()
                    }
                }
            }
            Divider()
            fold("\(runningNumber) working", count: running.count, isOpen: $showsRunning, works: running)
            Divider()
            fold("\(finishedNumber) finished", count: finished.count, isOpen: $showsFinished, works: finished)
            Divider()
            Button(action: showBoard) {
                foldLabel(
                    elsewhere > 0 ? "\(elsewhere) set aside, notes and planned" : "Show everything on the board",
                    systemImage: "rectangle.split.3x1"
                )
            }
            .buttonStyle(.plain)
            .help("Open the board, which also has older results and helpers")
        }
        .background(TendSurfacePalette.sidebar(for: colorScheme))
    }

    private func question(_ item: FleetTurnItem) -> String {
        switch item {
        case .decision(let decision): decision.title
        case .work(let work): questions.line(for: work.focus) ?? work.headline
        }
    }

    private func row(_ item: FleetTurnItem) -> some View {
        let isShown = item.id == shownID
        let owner: String
        let about: String?
        switch item {
        case .decision(let decision):
            owner = decision.asker ?? decision.host.alias
            about = decision.summary
        case .work(let work):
            owner = work.focus.map(FleetBoard.owner) ?? work.hostAliases.first ?? ""
            about = work.title
        }
        return Button {
            selectedID = item.id
        } label: {
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 5) {
                    Text(verbatim: item.repo ?? owner)
                        .font(TendType.meta.weight(.semibold))
                        .foregroundStyle(TendInk.label(colorScheme))
                    if item.repo != nil {
                        Text(verbatim: "· \(owner)")
                            .font(TendType.meta)
                            .foregroundStyle(TendInk.secondary(colorScheme))
                    }
                    Spacer(minLength: 4)
                    if let since = item.since {
                        TendRelativeTime(since)
                            .font(TendType.meta)
                            .monospacedDigit()
                            .foregroundStyle(TendInk.secondary(colorScheme))
                            .fixedSize()
                    }
                }
                .lineLimit(1)
                Text(verbatim: question(item))
                    .font(TendType.body.weight(.semibold))
                    .foregroundStyle(TendInk.label(colorScheme))
                    .lineLimit(2)
                    .multilineTextAlignment(.leading)
                if let about, !about.isEmpty, about != question(item) {
                    Text(verbatim: about)
                        .font(TendType.meta)
                        .foregroundStyle(TendInk.secondary(colorScheme))
                        .lineLimit(1)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .background(isShown ? Color.accentColor.opacity(0.14) : Color.clear)
            .overlay(alignment: .leading) {
                if isShown { Rectangle().fill(Color.accentColor).frame(width: 3) }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(isShown ? .isSelected : [])
        .accessibilityIdentifier("tend.home.waiting")
    }

    private func foldLabel(_ title: LocalizedStringKey, systemImage: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: systemImage)
                .font(TendType.label)
                .frame(width: 14)
                .foregroundStyle(TendInk.secondary(colorScheme))
            Text(title)
                .font(TendType.detail.weight(.medium))
                .monospacedDigit()
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 14)
        .frame(height: 38)
        .contentShape(Rectangle())
    }

    private func fold(_ title: LocalizedStringKey, count: Int, isOpen: Binding<Bool>, works: [FleetWork]) -> some View {
        VStack(spacing: 0) {
            Button {
                isOpen.wrappedValue.toggle()
            } label: {
                foldLabel(title, systemImage: isOpen.wrappedValue ? "chevron.down" : "chevron.right")
            }
            .buttonStyle(.plain)
            .disabled(count == 0)
            if isOpen.wrappedValue, count > 0 {
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(works) { work in
                            FleetCompactRow(work: work, isSelected: work.id == shownID, movedFrom: nil) { selectedID = work.id }
                        }
                    }
                    .padding(.horizontal, 8)
                    .padding(.bottom, 8)
                }
                .frame(maxHeight: 220)
            }
        }
    }

    // MARK: - The shown item

    @ViewBuilder
    private var detail: some View {
        if let item = items.first(where: { $0.id == shownID }) {
            switch item {
            case .decision(let decision):
                VStack(spacing: 0) {
                    bar(title: decision.project ?? decision.host.alias, about: decision.asker, cardID: item.cardID, menu: nil)
                    Divider()
                    decisionDetail(decision)
                        .disabled(settling)
                }
            case .work(let work):
                if let hosted = work.focus, detailsFor != work.id {
                    answer(work, hosted, cardID: item.cardID)
                } else {
                    details(work, cardID: item.cardID)
                }
            }
        } else if let work = (running + finished).first(where: { $0.id == shownID }) {
            if attachment.isActive, let hosted = work.focus, detailsFor != work.id {
                // Answered in its terminal: stays until the person leaves.
                answer(work, hosted, cardID: work.id)
            } else {
                details(work, cardID: work.id)
            }
        } else {
            nobody
        }
    }

    /// Task details, with the way back to the question when one waits.
    private func details(_ work: FleetWork, cardID: String) -> some View {
        VStack(spacing: 0) {
            if detailsFor == work.id, let hosted = work.focus {
                bar(title: work.project ?? hosted.host.alias, about: work.title, cardID: cardID, menu: (work, hosted))
                Divider()
            }
            inspector(work)
        }
    }

    private var nobody: some View {
        VStack(spacing: 8) {
            Image(systemName: "checkmark.circle")
                .font(.system(size: 30))
                .foregroundStyle(.green)
            Text("Nobody is waiting for you")
                .font(TendType.page)
            Text(runningNumber > 0
                ? "Agents are working. The menu bar shows when one stops for you."
                : "No agent is working. Start a task, or open an agent in a terminal.")
                .font(TendType.body)
                .foregroundStyle(TendInk.secondary(colorScheme))
                .multilineTextAlignment(.center)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func bar(title: String, about: String?, cardID: String, menu: (work: FleetWork, hosted: TendHostedAgent)?) -> some View {
        let next = FleetFocusSelection.following(shownID, in: ids)
        return HStack(spacing: 10) {
            HStack(spacing: 6) {
                Text(verbatim: title).font(TendType.section)
                if let about {
                    Text(verbatim: "· \(about)")
                        .font(TendType.body)
                        .foregroundStyle(TendInk.secondary(colorScheme))
                }
            }
            .lineLimit(1)
            Spacer(minLength: 8)
            if ids.contains(shownID ?? ""), let later = later(cardID) { later.fixedSize() }
            if let next, next != shownID {
                Button { selectedID = next } label: {
                    HStack(spacing: 5) {
                        Text("Next")
                        Text(verbatim: "⌘↓").foregroundStyle(.secondary)
                    }
                }
                .buttonStyle(.tendSecondary)
                .keyboardShortcut(.downArrow, modifiers: .command)
                .help("Leave this one waiting and show the next")
                .accessibilityIdentifier("tend.home.next")
            }
            if let menu {
                Menu {
                    if detailsFor == menu.work.id {
                        Button("Back to the Question") { detailsFor = nil }
                    } else {
                        Button("Task Details") { detailsFor = menu.work.id }
                    }
                    Button("Open in a Tab") { open(menu.hosted) }
                } label: {
                    Image(systemName: "ellipsis")
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                .help("More")
            }
        }
        .padding(.horizontal, 18)
        .frame(height: 50)
    }

    private func answer(_ work: FleetWork, _ hosted: TendHostedAgent, cardID: String) -> some View {
        VStack(spacing: 0) {
            bar(title: work.project ?? hosted.host.alias, about: "\(FleetBoard.owner(hosted)) · \(work.title)",
                cardID: cardID, menu: (work, hosted))
            Divider()
            FleetFocusAnswer(
                model: model, attachment: attachment, work: work, hosted: hosted,
                isWaiting: ids.contains(work.id), settling: settling,
                question: questions.line(for: hosted) ?? work.headline, open: open, reply: { reply(work) }
            )
        }
    }
}

/// The shown agent: its question with its answers, and its terminal.
private struct FleetFocusAnswer<Reply: View>: View {
    @ObservedObject var model: AppModel
    @ObservedObject var attachment: FleetPaneAttachment
    let work: FleetWork
    let hosted: TendHostedAgent
    let isWaiting: Bool
    let settling: Bool
    let question: String
    let open: (TendHostedAgent) -> Void
    @ViewBuilder let reply: () -> Reply
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        let waits = ["waiting_input", "waiting_choice"].contains(hosted.agent.state)
        let live = TendAgentAttentionCenter.paneIdentity(for: hosted).flatMap { model.executionSnapshot.watchPane(id: $0) }
        let canType = FleetBlockerAction.canControl(hosted, model: model)
        let provider = FleetChoicePanel<EmptyView>.providerWait(hosted)
        VStack(spacing: 0) {
            if !isWaiting {
                Label("Answered. This agent is no longer waiting for you.", systemImage: "checkmark.circle.fill")
                    .font(TendType.detail.weight(.medium))
                    .foregroundStyle(.green)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 18)
                    .padding(.vertical, 10)
                Divider()
            } else if !attachment.isActive {
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        // A choice read off the screen says its own question.
                        if provider || hosted.agent.state != "waiting_choice" || !canType {
                            Text(verbatim: question)
                                .font(TendType.section)
                                .fixedSize(horizontal: false, vertical: true)
                                .textSelection(.enabled)
                        }
                        if waits, canType || (hosted.host.local && provider) {
                            FleetChoicePanel(model: model, hosted: hosted, fallback: reply)
                                .id(FleetScreenQuestion.key(hosted))
                        } else if canType {
                            reply()
                        }
                        // Without a terminal here: where to answer instead,
                        // and what a limited agent can do.
                        if live == nil || !canType || hosted.agent.status.isLimited {
                            FleetBlockerAction(model: model, hosted: hosted, open: open)
                        }
                    }
                    .frame(maxWidth: 760, alignment: .leading)
                    .padding(18)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 340)
                .fixedSize(horizontal: false, vertical: true)
                .disabled(settling)
                Divider()
            }
            if let live {
                terminal(live, canType: canType)
            } else {
                Spacer(minLength: 0)
            }
        }
    }

    private func terminal(_ pane: TendWatchPane, canType: Bool) -> some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                if attachment.sessionID != nil {
                    Label("Typing goes to this agent", systemImage: "keyboard")
                        .foregroundStyle(.green)
                    Spacer()
                    Button("Stop Typing") { attachment.stop(model: model) }
                        .buttonStyle(.tendSecondary)
                        .controlSize(.small)
                } else {
                    Label("Its terminal", systemImage: "terminal")
                        .foregroundStyle(TendInk.secondary(colorScheme))
                    if let problem = attachment.problem {
                        Text(problem).foregroundStyle(.red).lineLimit(2)
                    }
                    Spacer()
                    if attachment.isAttaching { ProgressView().controlSize(.mini) }
                    Button("Type Here") { attachment.attach(pane, model: model) }
                        .buttonStyle(.tendSecondary)
                        .controlSize(.small)
                        .disabled(!canType || settling || model.isAttachingPane)
                        .help(canType ? "Answer in the agent's own terminal" : "This host is available in observe mode only")
                        .accessibilityIdentifier("tend.home.typeHere")
                }
            }
            .font(TendType.detail)
            .padding(.horizontal, 18)
            .frame(height: 38)
            if let session = attachment.sessionID.flatMap({ id in model.sessions.first { $0.id == id } }), !session.exited {
                TerminalPane(
                    client: model.client,
                    sessionID: session.id,
                    replayInitialHistory: session.hasBeenAttached == true,
                    showsToolbar: false,
                    onExit: { attachment.exited(model: model) }
                )
                .id(session.id)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .clipped()
            } else {
                PaneCaptureView(
                    client: model.client,
                    target: TendPaneTarget(host: pane.host, pane: pane.pane),
                    showsHeader: false
                )
                .id(pane.id)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
    }
}
