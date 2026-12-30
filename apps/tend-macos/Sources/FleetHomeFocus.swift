// Home's first screen: what waits for the person on the left, and the one
// being answered on the right, with its question, its choices as buttons and
// its terminal. Everything else the board has (projects, folds, triage,
// planned work) is one step away in the "Board" layout.
import SwiftUI

/// The question on a waiting agent's screen, for agents whose own notice
/// only says that they wait.
enum FleetScreenQuestion {
    /// One question: the agent, when it began to wait and what it reported.
    static func key(_ hosted: TendHostedAgent) -> String {
        "\(hosted.id)|\(hosted.agent.agentSessionID)|\(hosted.agent.stateEnteredAt ?? "")|\(hosted.agent.lastNotification ?? "")"
    }

    /// The wait a typed answer is for. Without the notice: a reminder about
    /// the same question must not take the focus from the answer field.
    static func wait(_ hosted: TendHostedAgent) -> String {
        "\(hosted.id)|\(hosted.agent.agentSessionID)|\(hosted.agent.stateEnteredAt ?? "")|\(hosted.agent.awaitingReply?.question ?? "")"
    }

    /// The notice names no question: "waiting on AskUserQuestion",
    /// "codex permission: shell".
    static func isMissing(_ hosted: TendHostedAgent) -> Bool {
        guard ["waiting_input", "waiting_choice"].contains(hosted.agent.state) else { return false }
        if case .asked = hosted.agent.status { return false }
        guard let note = hosted.agent.lastNotification, !note.isEmpty else { return true }
        return FleetBoard.isGenericNotice(note) || note.hasPrefix("codex permission:")
    }

    /// The agent waits on a choice or a permission, which words typed at it
    /// must not answer. `screenLine` is the question last read off its
    /// screen, if any.
    @MainActor
    static func isChoice(_ hosted: TendHostedAgent, screenLine: String? = nil) -> Bool {
        guard hosted.agent.state != "waiting_choice" else { return true }
        guard hosted.agent.state == "waiting_input" else { return false }
        if screenLine != nil || FleetChoicePanel<EmptyView>.providerWait(hosted) { return true }
        let note = hosted.agent.lastNotification?.lowercased() ?? ""
        return note.hasPrefix("claude asks: ")
            || ["askuserquestion", "needs your permission", "approval required"].contains { note.contains($0) }
    }

    /// The agent waits for the person: a choice, a permission, or words.
    static func waits(_ agent: TendAgent) -> Bool {
        if case .asked = agent.status { return true }
        return ["waiting_input", "waiting_choice"].contains(agent.state)
    }

    /// One line of a dialog: its question, and the command it is about.
    static func line(_ dialog: FleetChoiceDialog) -> String {
        let lines = dialog.question.components(separatedBy: "\n")
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty && !$0.hasPrefix("☐") && !$0.hasPrefix("☒") }
        guard let end = lines.lastIndex(where: { $0.hasSuffix("?") }) ?? lines.indices.last else { return dialog.question }
        // A narrow terminal breaks the question: its next row starts small.
        var start = end
        while start > 0, end - start < 3, lines[start].first?.isLowercase == true { start -= 1 }
        let asked = lines[start...end].joined(separator: " ")
        let question = asked.hasPrefix("? ") ? String(asked.dropFirst(2)) : asked
        guard let command = lines.first(where: { $0.hasPrefix("$ ") }), command != asked else { return question }
        return "\(question) \(command.dropFirst(2))"
    }
}

@MainActor
final class FleetScreenQuestions: ObservableObject {
    /// By `FleetScreenQuestion.key`; "" when the screen showed no choice.
    @Published private(set) var lines: [String: String] = [:]

    /// What any list read last, by agent, for screens that read none.
    private static var latest: [String: (key: String, line: String)] = [:]

    static func known(_ hosted: TendHostedAgent) -> String? {
        guard let entry = latest[hosted.id], entry.key == FleetScreenQuestion.key(hosted), !entry.line.isEmpty else { return nil }
        return entry.line
    }

    /// A unit's headline, with the question on its agent's screen when that
    /// is known and the headline is that agent's own.
    static func headline(_ work: FleetWork) -> String {
        guard work.lane == .needsYou, let focus = work.focus, let line = known(focus) else { return work.headline }
        let owner = "\(FleetBoard.owner(focus)): "
        return work.headline.hasPrefix(owner) ? owner + line : line
    }

    func line(for hosted: TendHostedAgent?) -> String? {
        guard let hosted, let line = lines[FleetScreenQuestion.key(hosted)], !line.isEmpty else { return nil }
        return line
    }

    /// `hosted` waits and its screen was not read yet: whether words could
    /// land in a choice is not known.
    func isUnread(_ hosted: TendHostedAgent?) -> Bool {
        guard let hosted, FleetScreenQuestion.waits(hosted.agent) else { return false }
        return lines[FleetScreenQuestion.key(hosted)] == nil
    }

    /// What the choice buttons' own read found: they and the message box
    /// have to go by the same screen, whichever read came through.
    func note(_ dialog: FleetChoiceDialog?, for hosted: TendHostedAgent) {
        let key = FleetScreenQuestion.key(hosted)
        let line = dialog.map(FleetScreenQuestion.line) ?? ""
        if lines[key] != line { lines[key] = line }
        Self.latest[hosted.id] = (key, line)
    }

    /// Reads those screens every half minute while the list is up: a dialog
    /// with several questions moves on without a new report. `all` reads
    /// also the agents whose notice says their question.
    func watch(_ agents: [TendHostedAgent], all: Bool = false, client: TendIPCClient) async {
        while !Task.isCancelled {
            await load(agents, all: all, client: client)
            guard all || agents.contains(where: FleetScreenQuestion.isMissing) else { return }
            try? await Task.sleep(for: .seconds(30))
        }
    }

    /// One at a time; a failed read keeps the line it had.
    private func load(_ agents: [TendHostedAgent], all: Bool, client: TendIPCClient) async {
        let live = Set(agents.map(FleetScreenQuestion.key))
        if lines.keys.contains(where: { !live.contains($0) }) { lines = lines.filter { live.contains($0.key) } }
        for hosted in agents where all || FleetScreenQuestion.isMissing(hosted) {
            let key = FleetScreenQuestion.key(hosted)
            guard let pane = hosted.pane else {
                if lines[key] == nil { lines[key] = "" }
                continue
            }
            guard let capture = try? await client.captureFleetPane(host: hosted.host, pane: pane), !Task.isCancelled else {
                if Task.isCancelled { return }
                if lines[key] == nil { lines[key] = "" }
                continue
            }
            note(capture.screenText.flatMap(FleetChoiceDialog.open), for: hosted)
        }
    }
}

extension TendHostedAgent {
    /// What it says it needs, in the words on its screen when known.
    @MainActor var shownNotice: String? {
        agent.currentNotice == nil ? nil : FleetScreenQuestions.known(self) ?? agent.shownNotice
    }
}

extension TendWatchPane {
    var hosted: TendHostedAgent? {
        agent.map { TendHostedAgent(host: host, agent: $0, pane: pane) }
    }
}

/// A waiting agent's question and its answers: the choices as buttons, or
/// `reply` for one that takes words. Home and Explore show the same.
struct FleetAgentQuestion<Reply: View>: View {
    @ObservedObject var model: AppModel
    let hosted: TendHostedAgent
    let question: String
    /// The question last read off the screen: a new one reads its choices.
    let screenLine: String?
    let hasTerminal: Bool
    /// What that terminal shows now; nil while it shows nothing or is typed in.
    let terminalScreen: String?
    let open: (TendHostedAgent) -> Void
    /// Told what the choices' own read of the screen found.
    var onRead: (FleetChoiceDialog?) -> Void = { _ in }
    @ViewBuilder let reply: () -> Reply
    /// Its permission dialog was read, and the choices below repeat it.
    @State private var saysRequest = false

    var body: some View {
        let canType = FleetBlockerAction.canControl(hosted, model: model)
        let provider = FleetChoicePanel<EmptyView>.providerWait(hosted)
        let picks = ["waiting_input", "waiting_choice"].contains(hosted.agent.state) && (canType || (hosted.host.local && provider))
        VStack(alignment: .leading, spacing: 10) {
            // A choice read off the screen says its own question.
            if (provider && !saysRequest) || !picks { questionText }
            if picks {
                FleetChoicePanel(model: model, hosted: hosted, screenLine: screenLine, terminalScreen: terminalScreen, onRead: {
                    saysRequest = $0 != nil
                    onRead($0)
                }) {
                    VStack(alignment: .leading, spacing: 10) {
                        questionText
                        reply()
                    }
                }
                .id(hosted.id)
            } else if canType {
                reply()
            }
            // Without a terminal here: where to answer instead, and what a
            // limited agent can do.
            if !hasTerminal || !canType || hosted.agent.status.isLimited {
                FleetBlockerAction(model: model, hosted: hosted, open: open)
            }
        }
    }

    private var questionText: some View {
        Text(verbatim: question)
            .font(TendType.section)
            .fixedSize(horizontal: false, vertical: true)
            .textSelection(.enabled)
    }
}

/// Which item the right side shows, and what happens to it when it is
/// answered.
enum FleetFocusSelection {
    /// The item to show after the waiting list changed. `current` stays while
    /// it still waits, and when it is not from this list (a unit picked under
    /// Working or Finished). Otherwise the item after it in the old order,
    /// else the first.
    static func next(current: String?, old: [String], new: [String]) -> String? {
        guard let current else { return new.first }
        if new.contains(current) { return current }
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

/// Takes no click or key for a moment after `id` changes: a press meant for
/// the question that was here cannot answer the one that replaced it.
struct FleetSettles<ID: Equatable & Sendable>: ViewModifier {
    let id: ID
    @State private var settled: ID?

    func body(content: Content) -> some View {
        content
            .disabled(settled != id)
            // Forgotten at once, so going back to `id` within the moment
            // waits again.
            .onChange(of: id) { _ in settled = nil }
            .task(id: id) {
                try? await Task.sleep(for: .milliseconds(700))
                if !Task.isCancelled { settled = id }
            }
    }
}

/// The terminal the person types in, and whose it is. While there is one,
/// Home shows its own agent and nothing else, so the title above a terminal
/// always names the agent that gets the keys. Ends its session when another
/// item is picked or Home goes away, as the pane's own tab does.
@MainActor
final class FleetPaneAttachment: ObservableObject {
    struct Target {
        let work: FleetWork
        let hosted: TendHostedAgent
        let pane: TendWatchPane
    }

    @Published private(set) var target: Target?
    @Published private(set) var sessionID: String?
    /// Why the last attach failed, and for which agent.
    @Published private(set) var problem: (agentID: String, text: String)?
    private var task: Task<Void, Never>?

    func attach(_ target: Target, model: AppModel) {
        guard self.target == nil, !model.isAttachingPane else { return }
        self.target = target
        problem = nil
        task = Task {
            let session = await model.attach(pane: target.pane, selectShell: false)
            if Task.isCancelled {
                // Closed mid-attach: the session tendd just made is ours to end.
                if let session { Self.end(session.id, model: model) }
                return
            }
            task = nil
            sessionID = session?.id
            if session == nil {
                problem = (target.hosted.id, model.attachError ?? String(localized: "Could not open the agent's terminal."))
                self.target = nil
            }
        }
    }

    func stop(model: AppModel) {
        task?.cancel()
        task = nil
        problem = nil
        let id = sessionID
        sessionID = nil
        target = nil
        if let id { Self.end(id, model: model) }
    }

    /// The session ended by itself.
    func exited(model: AppModel) {
        guard sessionID != nil else { return }
        sessionID = nil
        target = nil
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
    /// Of those, agents that stopped for want of an account.
    let needAccount: Int
    /// A host or project filter is on.
    let filtered: Bool
    /// The selected item when no list here has it: an older result, a
    /// decision put off that a notification opened.
    let picked: FleetWork?
    let pickedDecision: FleetDecision?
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
    @Environment(\.colorScheme) private var colorScheme

    private var ids: [String] { items.map(\.id) }

    private var shownID: String? {
        if let target = attachment.target { return target.work.id }
        if let selectedID, ids.contains(selectedID) || picked != nil || pickedDecision != nil { return selectedID }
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
            if selectedID == nil { selectedID = ids.first }
        }
        // While the person types, the list may change under them; what comes
        // next is decided when they stop.
        .onChange(of: ids) { ids in
            if attachment.target == nil { advance(to: ids) }
        }
        .onChange(of: attachment.target == nil) { ended in
            if ended { advance(to: ids) }
        }
        .onChange(of: selectedID) { id in
            if let target = attachment.target, target.work.id != id { attachment.stop(model: model) }
            // Closing the details goes back to that item's question.
            if id == nil { selectedID = detailsFor ?? ids.first }
            detailsFor = nil
        }
        .onChange(of: attachment.target?.work.id) { id in
            if let id, selectedID != id { selectedID = id }
        }
        .onDisappear { attachment.stop(model: model) }
        .task(id: waitingAgents.map(FleetScreenQuestion.key)) {
            await questions.watch(waitingAgents, client: model.client)
        }
    }

    private func advance(to ids: [String]) {
        let next = FleetFocusSelection.next(current: selectedID ?? lastIDs.first, old: lastIDs, new: ids)
        lastIDs = ids
        if next != selectedID { selectedID = next }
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
            if needAccount > 0 {
                Button(action: showBoard) {
                    foldLabel("\(needAccount) need an account", systemImage: "person.crop.circle.badge.exclamationmark")
                        .foregroundStyle(TendInk.state(.orange, colorScheme))
                }
                .buttonStyle(.plain)
                .help("Open the board, where you can change their account")
                Divider()
            }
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
        if let target = attachment.target {
            answer(target.work, target.hosted, cardID: target.work.id)
        } else if let item = items.first(where: { $0.id == shownID }) {
            switch item {
            case .decision(let decision):
                decisionPane(decision, cardID: item.cardID)
            case .work(let work):
                if let hosted = work.focus, detailsFor != work.id {
                    answer(work, hosted, cardID: item.cardID)
                } else {
                    VStack(spacing: 0) {
                        bar(title: work.project ?? work.hostAliases.first ?? "", about: work.title, cardID: item.cardID,
                            menu: work.focus.map { (work, $0) })
                        Divider()
                        inspector(work)
                            .modifier(FleetSettles(id: work.id))
                    }
                }
            }
        } else if let picked {
            inspector(picked)
        } else if let pickedDecision {
            decisionPane(pickedDecision, cardID: FleetTurnItem.decision(pickedDecision).cardID)
        } else {
            nobody
        }
    }

    private func decisionPane(_ decision: FleetDecision, cardID: String) -> some View {
        VStack(spacing: 0) {
            bar(title: decision.project ?? decision.host.alias, about: decision.asker, cardID: cardID, menu: nil)
            Divider()
            decisionDetail(decision)
                .modifier(FleetSettles(id: decision.id))
        }
    }

    /// An all-clear only when the whole list was read and nothing hides.
    private var nobody: some View {
        VStack(spacing: 8) {
            Image(systemName: note != nil ? "exclamationmark.circle" : filtered ? "line.3.horizontal.decrease.circle" : "checkmark.circle")
                .font(TendType.page).imageScale(.large)
                .foregroundStyle(note != nil ? Color.orange : filtered ? Color.secondary : Color.green)
            Group {
                if note != nil {
                    Text("There may be more waiting for you")
                } else if filtered {
                    Text("Nobody under this filter is waiting for you")
                } else {
                    Text("Nobody is waiting for you")
                }
            }
            .font(TendType.page)
            Group {
                if let note {
                    Text(verbatim: note)
                } else if filtered {
                    Text("Clear the filter to see every host and project.")
                } else if runningNumber > 0 {
                    Text("Agents are working. The menu bar shows when one stops for you.")
                } else {
                    Text("No agent is working. Start a task, or open an agent in a terminal.")
                }
            }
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
                            .disabled(attachment.target != nil)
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
                question: questions.line(for: hosted) ?? work.headline, screenLine: questions.line(for: hosted), open: open,
                showDetails: { detailsFor = work.id }, reply: { reply(work) }
            )
        }
    }
}

/// The text a pane's preview shows, and whose it is.
struct FleetShownScreen: Equatable {
    let pane: TendWatchPaneIdentity
    let screen: String?
}

/// The shown agent: its question with its answers, and its terminal.
private struct FleetFocusAnswer<Reply: View>: View {
    @ObservedObject var model: AppModel
    @ObservedObject var attachment: FleetPaneAttachment
    let work: FleetWork
    let hosted: TendHostedAgent
    let question: String
    /// The question last read off the screen: a new one reads its choices.
    let screenLine: String?
    let open: (TendHostedAgent) -> Void
    let showDetails: () -> Void
    @ViewBuilder let reply: () -> Reply
    @Environment(\.colorScheme) private var colorScheme

    /// The attached session, once the model has listed it.
    @State private var listedSession: String?
    /// The preview's screen: a permission is answered only as shown there.
    @State private var shown: FleetShownScreen?

    private var isAttached: Bool { attachment.target != nil }

    private var session: TendSession? {
        attachment.sessionID.flatMap { id in model.sessions.first { $0.id == id } }
    }

    var body: some View {
        // The terminal typed in stays, also when its pane leaves a snapshot.
        let live = attachment.target?.pane
            ?? TendAgentAttentionCenter.paneIdentity(for: hosted).flatMap { model.executionSnapshot.watchPane(id: $0) }
        let canType = FleetBlockerAction.canControl(hosted, model: model)
        VStack(spacing: 0) {
            if !isAttached {
                ScrollView {
                    asked(live: live)
                        .frame(maxWidth: 760, alignment: .leading)
                        .padding(18)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 340)
                .fixedSize(horizontal: false, vertical: true)
                .modifier(FleetSettles(id: FleetScreenQuestion.wait(hosted)))
                Divider()
            } else if model.hostedAgent(id: hosted.id)?.agent.status.needsAttention == false {
                Label("Answered. This agent is no longer waiting for you.", systemImage: "checkmark.circle.fill")
                    .font(TendType.detail.weight(.medium))
                    .foregroundStyle(.green)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 18)
                    .padding(.vertical, 10)
                Divider()
            }
            if let live {
                terminal(live, canType: canType)
            } else {
                Spacer(minLength: 0)
            }
        }
        // A refresh can see the end before the terminal does.
        .task(id: [attachment.sessionID, session.map { "\($0.exited)" }, "\(model.isConnected)"]) {
            if let session {
                listedSession = session.id
                if session.exited { attachment.exited(model: model) }
            } else if let id = attachment.sessionID, listedSession == id, model.isConnected {
                // tendd restarted: it no longer has the session.
                attachment.exited(model: model)
            }
        }
    }

    private func asked(live: TendWatchPane?) -> some View {
        let others = FleetBoard.waiting(work).filter { $0.id != hosted.id }.count
        return VStack(alignment: .leading, spacing: 10) {
            FleetAgentQuestion(
                model: model, hosted: hosted, question: question, screenLine: screenLine,
                hasTerminal: live != nil,
                terminalScreen: live.flatMap { shown?.pane == $0.id ? shown?.screen : nil }, open: open, reply: reply
            )
            if others > 0 {
                Button("\(others) more waiting in this task", action: showDetails)
                    .buttonStyle(.tendGhost)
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
                    if let problem = attachment.problem, problem.agentID == hosted.id {
                        Text(verbatim: problem.text).foregroundStyle(.red).lineLimit(2)
                    }
                    Spacer()
                    if isAttached { ProgressView().controlSize(.mini) }
                    Button("Type Here") { attachment.attach(.init(work: work, hosted: hosted, pane: pane), model: model) }
                        .buttonStyle(.tendSecondary)
                        .controlSize(.small)
                        .disabled(!canType || isAttached || model.isAttachingPane)
                        .help(canType ? "Answer in the agent's own terminal" : "This host is available in observe mode only")
                        .accessibilityIdentifier("tend.home.typeHere")
                }
            }
            .font(TendType.detail)
            .padding(.horizontal, 18)
            .frame(height: 38)
            if let session, !session.exited {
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
                    showsHeader: false,
                    onScreen: { [id = pane.id] in shown = FleetShownScreen(pane: id, screen: $0) }
                )
                .id(pane.id)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
    }
}
