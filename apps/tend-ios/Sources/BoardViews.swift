// Home's lanes drawn from the daemon's board (`DeviceHome`): units and
// decisions in its order and project groups, the Mac's folds, and a unit's
// detail with its stages, agents and helpers.
import SwiftUI
import UIKit

/// A lane's project heading: a project, "No project", or tend's own asks.
struct BoardGroupHeader: View {
    let group: BoardGroup

    var body: some View {
        if group.system {
            HStack(spacing: 6) {
                Image(systemName: "gearshape").imageScale(.small)
                Text("From tend itself").font(TendType.meta.weight(.semibold))
                Text(verbatim: "\(group.items.count)").font(TendType.meta).monospacedDigit().foregroundStyle(TendInk.tertiary)
            }
            .foregroundStyle(TendInk.secondary)
            .padding(.top, 4)
            .accessibilityAddTraits(.isHeader)
        } else {
            ProjectHeader(name: group.project ?? String(localized: "No project"), count: group.items.count)
        }
    }
}

/// One item of a lane: a decision card, or a unit that opens its detail.
struct BoardItemView: View {
    let item: BoardItem
    /// The project group it is listed in, for a decision's meta row.
    var project: String?
    var deferred = false
    var waiting = false
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(alignment: .trailing, spacing: 3) {
            if let wake = item.later?.snoozeWake { Text(verbatim: wake.label).font(.caption) }
            switch item {
            case .decision(let decision):
                DecisionWithChanges(decision: decision, project: project)
                if !deferred, case .question(let entry) = decision.kind, waiting || entry.canWaitOutside == true,
                   let generation = entry.generation, let authority = decision.later?.id {
                    TendOutsideAction(card: TendOutsideCard(authority: authority, generation: generation, waiting: waiting, canChange: entry.canWaitOutside == true, recheckAt: entry.waitingOnYou?.recheck_at)) { card, date, note in
                        try await model.setOutside(card, recheck: date, note: note)
                    }
                }
            case .unit(let unit):
                UnitLink(unit: unit)
            }
            if deferred, let card = item.later {
                ReturnLaterButton(card: card)
            } else if !waiting {
                LaterButton(card: item.later)
            }
        }
    }
}

/// The row carries only the identifier and revision. The lane presents the
/// choices once, outside the scroll view's rows and accessibility tree.
struct LaterButton: View {
    let card: LaterCard?
    @Environment(\.showLater) private var showLater

    var body: some View {
        if let card {
            Button("Later") { showLater(card) }
                .font(TendType.meta)
                .buttonStyle(.borderless)
                .frame(maxWidth: .infinity, alignment: .trailing)
        }
    }
}

private struct ReturnLaterButton: View {
    let card: LaterCard
    @Environment(AppModel.self) private var model
    @State private var submitting = false
    @State private var failure: String?

    var body: some View {
        Button("Return now") {
            guard !submitting else { return }
            submitting = true
            failure = nil
            Task {
                failure = await model.setLater(card, choice: nil)
                submitting = false
            }
        }
        .font(TendType.meta)
        .buttonStyle(.borderless)
        .frame(maxWidth: .infinity, alignment: .trailing)
        .disabled(submitting)
        if let failure { Text(failure).foregroundStyle(TendPalette.red).font(TendType.meta) }
    }
}

extension EnvironmentValues {
    @Entry var showLater: (LaterCard) -> Void = { _ in }
    @Entry var showOlderBatch: ([TendOlderSelection], TendOlderOutcome?) -> Void = { _, _ in }
}

struct LaterOptions: View {
    let card: LaterCard
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var submitting = false
    @State private var failure: String?

    var body: some View {
        NavigationStack {
            List {
                Button("One hour") { choose("hour") }
                Button("Tomorrow") { choose("tomorrow") }
                Button("Until it changes") { choose("until_change") }
                if submitting { ProgressView() }
                if let failure {
                    Label(failure, systemImage: "exclamationmark.circle")
                        .foregroundStyle(TendPalette.red)
                }
            }
            .disabled(submitting)
            .navigationTitle("Later")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }.disabled(submitting)
                }
            }
        }
        .presentationDetents([.medium])
        .interactiveDismissDisabled(submitting)
    }

    private func choose(_ choice: String) {
        guard !submitting else { return }
        submitting = true
        failure = nil
        Task {
            failure = await model.setLater(card, choice: choice)
            if failure == nil { dismiss() }
            submitting = false
        }
    }
}

/// A managed task opens its task page. A standalone agent opens its own
/// latest result and recent output.
struct UnitLink: View {
    let unit: BoardUnit
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(alignment: .trailing, spacing: 6) {
            Group {
                if unit.source?.kind != "work", !unit.id.hasPrefix("work:"),
                   unit.agents.count == 1, unit.helpers.isEmpty, unit.stages.count <= 1,
                   let agent = model.laneAgent(unit.agents[0]) {
                    NavigationLink(value: agent) { WorkCard(unit: unit) }
                } else {
                    NavigationLink(value: unit) { WorkCard(unit: unit) }
                }
            }
            .buttonStyle(.plain)
            if unit.lane == .yourTurn, !unit.handledLimit {
                BoardBlockerHandoff(unit: unit, agent: unit.focus)
            }
            ForEach(unit.providerApprovals) { approval in
                ProviderApprovalCard(approval: approval)
            }
            MarkReviewedButton(unit: unit)
        }
    }
}

private struct BoardBlockerHandoff: View {
    let unit: BoardUnit
    let agent: BoardAgent?
    @Environment(AppModel.self) private var model

    var body: some View {
        if let agent {
            let isFocus = agent.id == unit.focus?.id
            let approvals = isFocus ? unit.providerApprovals : []
            let needsHandoff = !agent.local || !model.operates || approvals.isEmpty
                || approvals.contains { model.failures[$0.id] != nil }
            if needsHandoff {
                let note = isFocus ? unit.headlineText ?? "" : ""
                let live = model.laneAgent(agent)?.agent
                BlockerHandoffView(
                    handoff: BlockerHandoff(state: agent.state, status: agent.status?.statusName,
                                            note: note, permission: !approvals.isEmpty),
                    address: BlockerHandoff.target(agent.host, agent.sessionID, live?.tmuxSocket, live?.pane)
                )
                .tendCard()
            }
        } else {
            BlockerHandoffView(
                handoff: .inspectRun,
                address: BlockerHandoff.target(unit.hosts.first, unit.source?.workspace, unit.source?.work)
            )
            .tendCard()
        }
    }
}

struct BlockerHandoffView: View {
    let handoff: BlockerHandoff
    let address: String?
    @State private var copiedTarget: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(handoff.instruction).font(TendType.meta.weight(.medium))
            if let address {
                Text("Use Tend for Mac or a terminal on the target host.")
                    .font(TendType.meta)
                    .foregroundStyle(TendInk.secondary)
                Text(verbatim: address)
                    .font(TendType.meta.monospaced())
                    .textSelection(.enabled)
                Button(copiedTarget == address ? "Target Copied" : "Copy Target") {
                    UIPasteboard.general.string = address
                    copiedTarget = address
                }
                .font(TendType.meta)
                .buttonStyle(.bordered)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Mark reviewed on a finished unit sets the
/// result aside until it changes again. Shown only where it can be
/// recorded: a device that reads the board, a finished unit not yet set
/// aside, with the key of the result shown.
struct MarkReviewedButton: View {
    let unit: BoardUnit
    var prominent = false
    @Environment(AppModel.self) private var model

    var body: some View {
        if model.canMarkReviewed(unit) {
            let slot = AppModel.reviewSlot(unit)
            let busy = model.busy.contains(slot)
            VStack(alignment: .trailing, spacing: 4) {
                Group {
                    if prominent {
                        button(busy).buttonStyle(.borderedProminent)
                    } else {
                        button(busy).buttonStyle(.bordered).font(TendType.meta.weight(.medium))
                    }
                }
                .disabled(busy)
                .accessibilityHint(String(localized: "Set this aside until it changes again"))
                .accessibilityIdentifier("looksGoodButton")
                if let failure = model.failures[slot] {
                    Label(failure, systemImage: "exclamationmark.circle")
                        .font(TendType.meta)
                        .foregroundStyle(TendPalette.red)
                        .fixedSize(horizontal: false, vertical: true)
                        .accessibilityIdentifier("looksGoodProblem")
                }
            }
        }
    }

    private func button(_ busy: Bool) -> some View {
        Button {
            Task { await model.markReviewed(unit) }
        } label: {
            HStack(spacing: 6) {
                if busy { ProgressView().controlSize(.small) }
                Label(String(localized: "Mark reviewed"), systemImage: "checkmark")
            }
        }
        .help(String(localized: "Set this aside until it changes again"))
    }
}

/// Your turn from the board: what each host's queue could not cover, then
/// decisions and units, the longest wait first, by project.
struct BoardYourTurn: View {
    let board: DeviceHome
    var filter: TurnFilter = .all
    let revealDecision: (String) -> Void
    @Environment(AppModel.self) private var model
    @Environment(\.showOlderBatch) private var showOlderBatch
    @State private var showsOlder = false
    @State private var showsDeferred = false
    @State private var collapsed: Set<String> = []
    @State private var batch: TurnTriageSelection?
    @State private var showsWaiting = false
    @State private var showsAccount = false

    var body: some View {
        if board.turnTargeting {
            Picker("Your turn scope", selection: Bindable(model).yourTurnShowsAll) {
                Text("Mine").tag(false)
                Text("All (\(board.count(.yourTurn)))").tag(true)
            }
            .pickerStyle(.segmented)
            .accessibilityIdentifier("turnScope")
        }
        if board.allClear {
            if model.showsFirstRun {
                FirstRunEmpty()
                    .accessibilityIdentifier("emptyQueue")
            } else {
                Empty(text: Lane.yourTurn.empty, mark: true)
                    .accessibilityIdentifier("emptyQueue")
            }
        }
        ForEach(board.decisionHosts, id: \.alias) { section in
            ForEach(section.unavailable, id: \.self) { reason in
                Label(String(localized: "\(section.alias): not everything could be read: \(reason)"), systemImage: "exclamationmark.triangle")
                    .font(TendType.meta)
                    .foregroundStyle(TendInk.secondary)
            }
            if section.truncated {
                Text("\(section.alias): showing the first ones; more are waiting.")
                    .font(TendType.meta)
                    .foregroundStyle(TendInk.secondary)
            }
        }
        if !board.coverageKnown || board.serverPartial {
            Label(String(localized: "Not every host's queue could be read, so more may need you."), systemImage: "exclamationmark.triangle")
                .font(TendType.meta)
                .foregroundStyle(TendPalette.orange)
                .accessibilityIdentifier("coverageUnknown")
        }
        if let undecoded = board.undecoded[.yourTurn], undecoded > 0 {
            Label(String(localized: "\(undecoded) more need you in a form this app cannot show yet. Open the dashboard in a browser, or update the app."), systemImage: "exclamationmark.triangle")
                .font(TendType.meta)
                .foregroundStyle(TendPalette.orange)
                .accessibilityIdentifier("undecoded")
        }
        let olderFYI = filter == .all && board.bulkOlder
            ? model.fyi.filter { $0.older && (!model.yourTurnShowsMine || $0.mine) } : []
        let older = board.older.filter(matches) + olderFYI.map(BoardItem.decision)
        let overdue = board.overdue.filter(matches)
        let deferred = board.deferred.filter(matches)
        let account = board.needsAccount.filter(matches)
        let waiting = board.waitingOnYou.filter(matches)
        let rows = self.rows
        if (filter != .all || model.yourTurnShowsMine), !board.allClear, rows.isEmpty, older.isEmpty, overdue.isEmpty, deferred.isEmpty, account.isEmpty, waiting.isEmpty {
            Empty(text: String(localized: "No matching decisions"))
        }
        let headings = rows.compactMap { row -> BoardGroup? in
            if case .heading(let group) = row { return group }
            return nil
        }
        let selectable = (headings.flatMap(\.items) + board.older.filter(matches)).compactMap(\.triageRow)
        let stale = selectable.filter(\.stale)
        if !stale.isEmpty {
            Button("Stale (\(stale.count))…") {
                batch = TurnTriageSelection(title: String(localized: "Stale"), cards: stale, stale: true)
            }
        }
        if selectable.count > 1 {
            Button("Select cards…") {
                batch = TurnTriageSelection(title: String(localized: "Your turn"), cards: selectable)
            }
        }
        ForEach(rows) { row in
            switch row {
            case .heading(let group):
                let project = group.system ? String(localized: "From tend itself") : group.project ?? String(localized: "No project")
                let name = [project, group.host].compactMap { $0 }.joined(separator: " · ")
                HStack {
                    Button {
                        if !collapsed.insert(group.id).inserted { collapsed.remove(group.id) }
                    } label: {
                        Label("\(name) (\(group.items.count))", systemImage: collapsed.contains(group.id) ? "chevron.right" : "chevron.down")
                    }
                    Spacer()
                    if group.items.contains(where: { $0.later?.triage != nil }) {
                        Button("Triage group…") {
                            batch = TurnTriageSelection(title: name, cards: group.items.compactMap(\.triageRow))
                        }
                    }
                }
                .font(TendType.meta)
                .buttonStyle(.borderless)
            case .card(let item, let project):
                BoardItemView(item: item, project: project)
            }
        }
        .sheet(item: $batch) { selection in
            TurnTriageSheet(selection: selection, refresh: { try await model.refreshTriage($0) }, close: { try await model.older($0) }) { cards, action in
                try await model.triage(cards, action: action)
            }
        }
        if !waiting.isEmpty {
            fold("Waiting on you (\(waiting.count))", isExpanded: $showsWaiting)
            if showsWaiting { ForEach(waiting) { BoardItemView(item: $0, waiting: true) } }
        }
        let selection: [TendOlderSelection] = older.compactMap { entry in
            guard case .decision(let decision) = entry else { return nil }
            switch decision.kind {
            case .question(let question): return TendOlderSelection(host: decision.host, id: question.requestID)
            case .result(let result): return TendOlderSelection(host: decision.host, id: result.id)
            case .waiting: return nil
            }
        }
        if board.olderSuggestions, selection.count >= 5 {
            TendOlderSuggestion(selection: selection, perform: { try await model.older($0) }, review: { showOlderBatch(selection, $0) })
        }
        if !older.isEmpty {
            fold("Older (\(older.count))", isExpanded: $showsOlder)
            if showsOlder {
                if board.bulkOlder {
                    Button("Close up to \(older.count)…") {
                        showOlderBatch(selection, nil)
                    }
                    .accessibilityIdentifier("olderPreview")
                }
                ForEach(older) { item in
                    if case .decision(let decision) = item, decision.fyi {
                        FYIRow(decision: decision)
                        LaterButton(card: decision.later)
                    } else {
                        BoardItemView(item: item)
                    }
                }
            }
        }
        if !deferred.isEmpty || !overdue.isEmpty {
            fold("Overdue/Deferred (\(deferred.count + overdue.count))", isExpanded: $showsDeferred)
                .accessibilityIdentifier("deferredGroup")
            if showsDeferred {
                if !overdue.isEmpty {
                    Text("Overdue").font(TendType.meta.weight(.semibold))
                    ForEach(overdue) { item in
                        if case .decision(let decision) = item {
                            Button {
                                revealDecision(decision.id)
                            } label: {
                                Label(decision.title, systemImage: "arrow.up")
                                    .font(TendType.meta)
                                    .multilineTextAlignment(.leading)
                            }
                            .buttonStyle(.plain)
                            .accessibilityIdentifier("overdueShortcut")
                        }
                    }
                }
                if !deferred.isEmpty {
                    Text("Later").font(TendType.meta.weight(.semibold))
                    ForEach(deferred) { BoardItemView(item: $0, deferred: true) }
                }
            }
        }
        if !account.isEmpty {
            fold("Needs account (\(account.count))", isExpanded: $showsAccount)
            if showsAccount {
                ForEach(account) { BoardItemView(item: $0) }
            }
        }
        if filter == .all {
            FYIGroup(excludesOlder: board.bulkOlder, mine: model.yourTurnShowsMine)
            if !model.yourTurnShowsMine { CantAnswerGroup() }
        }
    }

    private func matches(_ item: BoardItem) -> Bool {
        filter.includes(item.turnCategory) && (!model.yourTurnShowsMine || item.mine)
    }

    /// Give the lane's LazyVStack a stable, single child for each row so
    /// one large project does not materialize every card at once.
    private var rows: [Row] {
        let groups = (board.lanes[.yourTurn] ?? []).compactMap { group -> BoardGroup? in
            let items = group.items.filter(matches)
            return items.isEmpty ? nil : BoardGroup(project: group.project, system: group.system, items: items, projectID: group.projectID)
        }
        return groups.flatMap { group in
            let hosts = Dictionary(grouping: group.items, by: \.triageHost)
            return hosts.keys.sorted().flatMap { host -> [Row] in
                let items = hosts[host] ?? []
                let section = BoardGroup(project: group.project, system: group.system, items: items, host: host, projectID: group.projectID)
                return [.heading(section)] + (collapsed.contains(section.id) ? [] : items.map { Row.card($0, project: group.project) })
            }
        }
    }

    private enum Row: Identifiable {
        case heading(BoardGroup)
        case card(BoardItem, project: String?)

        var id: String {
            switch self {
            case .heading(let group): "heading:" + group.id
            case .card(.decision(let decision), _): decision.id
            case .card(let item, _): item.id
            }
        }
    }

    private func fold(_ title: LocalizedStringKey, isExpanded: Binding<Bool>) -> some View {
        Button {
            isExpanded.wrappedValue.toggle()
        } label: {
            HStack(spacing: 6) {
                Image(systemName: isExpanded.wrappedValue ? "chevron.down" : "chevron.right")
                    .font(.footnote.weight(.semibold))
                Text(title).font(TendType.meta.weight(.semibold))
                Spacer(minLength: 0)
            }
            .foregroundStyle(TendInk.secondary)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityValue(isExpanded.wrappedValue ? String(localized: "Expanded") : String(localized: "Collapsed"))
    }

}

/// In progress or Finished from the board, with the Mac's folds: possible
/// helpers, empty sessions and units idle over a day ("Earlier") each
/// behind a button, reviewed results behind "Show N reviewed".
struct BoardLaneItems: View {
    let board: DeviceHome
    let lane: Lane
    @State private var showsHelpers = false
    @State private var showsEmpty = false
    @State private var showsEarlier = false
    @State private var showsReviewed = false

    var body: some View {
        let folded = FoldedLane(board, lane: lane)
        if folded.groups.isEmpty, lane == .inProgress, folded.helpers.isEmpty, folded.empty.isEmpty, folded.earlier.isEmpty {
            Empty(text: lane.empty)
        }
        ForEach(folded.groups) { group in
            VStack(alignment: .leading, spacing: 10) {
                if folded.groups.count > 1 { BoardGroupHeader(group: group) }
                ForEach(group.items) { BoardItemView(item: $0, project: group.project) }
            }
        }
        fold(folded.helpers, shown: $showsHelpers, show: { String(localized: "\($0) possible helper sessions") }, hide: String(localized: "Hide possible helpers"), id: "foldHelpers")
        fold(folded.empty, shown: $showsEmpty, show: { String(localized: "\($0) empty sessions") }, hide: String(localized: "Hide empty sessions"), id: "foldEmpty")
        // One row for everything idle over a day: tendd's number when it
        // sends one.
        let earlier = board.earlierCount(folded)
        fold(folded.earlier, shown: $showsEarlier, show: { _ in String(localized: "Earlier (\(earlier))") }, hide: String(localized: "Hide earlier"), id: "foldEarlier")
        // The number tendd counted when it read the Looks Good marks.
        let reviewed = board.reviewedCount(lane)
        fold(folded.reviewed, shown: $showsReviewed, show: { _ in String(localized: "Show \(reviewed) reviewed") }, hide: String(localized: "Hide reviewed"), id: "foldReviewed")
        if let undecoded = board.undecoded[lane], undecoded > 0 {
            Label(String(localized: "\(undecoded) this app cannot show"), systemImage: "exclamationmark.triangle")
                .font(TendType.meta)
                .foregroundStyle(TendInk.secondary)
        }
    }

    @ViewBuilder
    private func fold(_ units: [BoardUnit], shown: Binding<Bool>, show: (Int) -> String, hide: String, id: String) -> some View {
        if !units.isEmpty {
            Button(shown.wrappedValue ? hide : show(units.count)) {
                withAnimation { shown.wrappedValue.toggle() }
            }
            .font(TendType.meta.weight(.medium))
            .buttonStyle(.borderless)
            .accessibilityIdentifier(id)
            if shown.wrappedValue {
                ForEach(units) { UnitLink(unit: $0) }
            }
        }
    }
}

/// One unit: what it is on, its stages, then the agents on it and the
/// helper sessions they started (the Mac's inspector, read-only here). An
/// agent opens its own detail: latest result, recent output.
struct WorkDetailView: View {
    let unit: BoardUnit
    @Environment(AppModel.self) private var model

    /// The unit as the latest board lists it; nil once it left the board.
    private var live: BoardUnit? {
        guard let board = model.visibleBoard else { return nil }
        for lane in Lane.board {
            for case .unit(let found) in board.items(lane) where found.id == unit.id { return found }
        }
        return nil
    }

    /// What is shown: the live unit, else the snapshot it was opened with,
    /// only while this device may still read the board.
    private var current: BoardUnit? {
        model.visibleBoard == nil ? nil : (live ?? unit)
    }

    var body: some View {
        if let u = current {
            detail(u)
        } else {
            ScrollView {
                if model.operates {
                    Empty(text: String(localized: "This task is no longer on the board."))
                } else {
                    DecideOnlyNotice()
                }
            }
            .padding(16)
            .background(TendSurface.workspace)
        }
    }

    private func detail(_ u: BoardUnit) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                VStack(alignment: .leading, spacing: 6) {
                    if u.source?.kind == "work", let project = u.source?.workspace {
                        Text("Project · \(project)")
                            .font(TendType.meta)
                            .foregroundStyle(TendInk.secondary)
                    }
                    Text(verbatim: u.titleText)
                        .font(.title2.weight(.semibold))
                        .fixedSize(horizontal: false, vertical: true)
                    HStack(spacing: 8) {
                        Label(u.lane.statusLabel, systemImage: u.lane.statusImage)
                            .font(TendType.meta.weight(.semibold))
                            .foregroundStyle(u.lane.tint)
                        if u.reviewed {
                            Label("Reviewed", systemImage: "checkmark.seal")
                                .font(TendType.meta)
                                .foregroundStyle(TendInk.secondary)
                        }
                        if u.source?.kind != "work", let repo = u.repo {
                            Text(verbatim: repo).font(TendType.meta).foregroundStyle(TendInk.secondary)
                        }
                        Spacer(minLength: 4)
                        if let time = u.time {
                            Text(time, format: .relative(presentation: .numeric, unitsStyle: .abbreviated))
                                .font(TendType.meta).monospacedDigit().foregroundStyle(TendInk.tertiary)
                        }
                    }
                }
                ForEach(Array(u.runs.enumerated()), id: \.offset) { _, run in
                    DetailSection(title: run.generation.map { String(localized: "Run · \($0)") } ?? String(localized: "Run")) {
                        VStack(alignment: .leading, spacing: 6) {
                            LabeledContent {
                                Text(verbatim: run.host)
                            } label: { Text("Host") }
                            if let checkout = run.checkout {
                                LabeledContent {
                                    Text(verbatim: checkout).textSelection(.enabled)
                                } label: { Text("Checkout") }
                            }
                            if let branch = run.branch {
                                LabeledContent {
                                    Text(verbatim: branch).textSelection(.enabled)
                                } label: { Text("Branch") }
                            }
                            if !run.terminals.isEmpty {
                                LabeledContent {
                                    Text(verbatim: run.terminals.joined(separator: ", ")).textSelection(.enabled)
                                } label: { Text("Terminal") }
                            }
                        }
                        .font(TendType.meta)
                    }
                }
                // Only on the unit the board lists now, finished with the
                // key of what is shown: never on the old snapshot.
                if let live = model.liveReviewable(u) {
                    MarkReviewedButton(unit: live, prominent: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                if let headline = u.headlineText {
                    InsetBox {
                        Text(TendMarkdown.attributed(headline))
                            .font(TendType.body)
                            .textSelection(.enabled)
                            .accessibilityIdentifier("workHeadline")
                    }
                }
                if let live, live.lane == .yourTurn, !live.handledLimit {
                    BoardBlockerHandoff(unit: live, agent: live.focus)
                    ForEach(live.providerApprovals) { approval in
                        ProviderApprovalCard(approval: approval)
                    }
                    ForEach((live.agents + live.helpers).filter { $0.needsAttention && $0.id != live.focus?.id }) {
                        BoardBlockerHandoff(unit: live, agent: $0)
                    }
                }
                // The unit's own questions and reported results, each
                // result with what it changed: the result next to the
                // conversation.
                let own = u.ownDecisions(model.visibleBoard?.allDecisions ?? [])
                if !own.isEmpty {
                    DetailSection(title: String(localized: "Result")) {
                        VStack(alignment: .leading, spacing: 10) {
                            ForEach(own) { DecisionWithChanges(decision: $0, autoLoad: true) }
                        }
                    }
                    .accessibilityIdentifier("taskResult")
                }
                if u.stages.count > 1 {
                    DetailSection(title: String(localized: "Stages")) {
                        VStack(alignment: .leading, spacing: 8) {
                            StageBar(unit: u)
                            ForEach(Array(u.stages.enumerated()), id: \.offset) { _, stage in
                                HStack(spacing: 8) {
                                    Circle().fill(stage.state.color).frame(width: 8, height: 8)
                                    Text(verbatim: stage.name).font(TendType.body.weight(.medium))
                                    if let owner = stage.owner {
                                        Text(verbatim: owner).font(TendType.meta).foregroundStyle(TendInk.secondary).lineLimit(1)
                                    }
                                    Spacer(minLength: 4)
                                    Text(stage.state.label).font(TendType.meta).foregroundStyle(TendInk.secondary)
                                }
                                .accessibilityElement(children: .combine)
                            }
                        }
                    }
                }
                agents(String(localized: "Agents"), u.agents, focus: u.focus)
                if !u.helpers.isEmpty {
                    agents(String(localized: "Helpers"), u.helpers, focus: nil)
                    Text("Sessions other agents started to help with this work.")
                        .font(TendType.meta)
                        .foregroundStyle(TendInk.tertiary)
                }
            }
            .padding(16)
            .frame(maxWidth: 760, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .background(TendSurface.workspace)
        .navigationTitle(u.titleText)
        .navigationBarTitleDisplayMode(.inline)
        .refreshable { await model.refresh() }
    }

    @ViewBuilder
    private func agents(_ title: String, _ refs: [BoardAgent], focus: BoardAgent?) -> some View {
        if !refs.isEmpty {
            DetailSection(title: title) {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(refs) { ref in
                        if let lane = model.laneAgent(ref) {
                            NavigationLink(value: lane) {
                                AgentRefRow(ref: ref, isFocus: ref.id == focus?.id, opens: true)
                            }
                            .buttonStyle(.plain)
                        } else {
                            AgentRefRow(ref: ref, isFocus: ref.id == focus?.id, opens: false)
                        }
                    }
                }
            }
        }
    }
}

/// An agent a unit names: its mark, who it is, where, and its status.
struct AgentRefRow: View {
    let ref: BoardAgent
    let isFocus: Bool
    let opens: Bool

    var body: some View {
        HStack(spacing: 10) {
            AgentLogo(kind: ref.kind ?? "", size: 18)
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: ref.label).font(TendType.body.weight(isFocus ? .semibold : .regular)).lineLimit(1)
                HStack(spacing: 4) {
                    HostGlyph(alias: ref.host, size: 13)
                    Text(verbatim: ref.host)
                    if let status = ref.status?.words.nonEmpty {
                        Text(verbatim: "· \(status)")
                    }
                }
                .font(TendType.meta)
                .foregroundStyle(TendSurface.metaText)
                .lineLimit(1)
            }
            Spacer(minLength: 4)
            AgentStatusTag(status: ref.agentStatus, showsLabel: false)
            if opens {
                Image(systemName: "chevron.right").font(TendType.meta.weight(.semibold)).foregroundStyle(TendInk.tertiary)
            }
        }
        .tendCard(stroke: isFocus ? ref.agentStatus.color.opacity(0.5) : TendSurface.border)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("agentRef")
    }
}
