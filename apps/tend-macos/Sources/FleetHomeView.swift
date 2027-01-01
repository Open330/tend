// Home: check what needs you, inspect a unit of work, start more.
import SwiftUI

struct FleetHomeView: View {
    /// Not observed: Home redraws from `homeBoard`, which publishes only what
    /// it shows. Read the model's other state in actions, not in `body`.
    let model: AppModel
    @ObservedObject var homeBoard: FleetHomeBoard
    private let pendingMessageID: String?
    /// A task whose panel opens once: where a provider-dialog handoff
    /// returns the person (`AppModel.pendingHomeUnitID`).
    private let pendingUnitID: String?
    @Environment(\.colorScheme) private var colorScheme

    @State private var selectedID: String?
    @State private var showsHosts = false
    @State private var showsAutomation = false
    @State private var hostFilter: String?
    @State private var projectFilter: String?
    @State private var reviewed = FleetReviewMarks(defaults: .standard)
    @State private var showsReviewed = false
    @State private var migrating = false
    /// Reply drafts per unit, kept while the inspector closes or the unit's
    /// focus changes, each bound to the question it was written for.
    @State private var drafts: [String: FleetReplyDraft] = [:]
    @State private var approvalSeed: FleetApprovalSeed?
    @State private var quickLook: FleetQuickLookTarget?
    @State private var showsReview = false
    @State private var suggestedOlder: TendOlderOutcome?
    @StateObject private var dismissSeen = TendDismissSeenModel()
    @State private var olderSelection: [TendOlderSelection]?
    @State private var showsLeftovers = false
    /// The daemon's decision queue, read while Home is on screen. The
    /// board keeps it, so the rail's badge counts the same decisions.
    @ObservedObject private var decisionFeed: FleetDecisionFeed
    /// Planned Work not started yet (`work_backlog_v1`).
    @StateObject private var backlogFeed = FleetBacklogFeed()
    /// Prompts and Work tendd sends when ready (`work_queue_v1`).
    @StateObject private var queueFeed = FleetQueueFeed()
    /// A commit or range from a decision's evidence, open in Changes.
    @State private var revisionTarget: FleetRevisionTarget?
    /// The unit whose checkout is open in the Changes sheet.
    @State private var changesUnitID: String?
    /// Where that unit's task started, when its record says.
    @State private var changesStart: TaskStart?
    @AppStorage("home.review.scope") private var reviewScope: FleetReviewScope = .day
    @AppStorage(TendPreferences.homeAnimatesMovesKey) private var animatesMoves = true
    @AppStorage(TendPreferences.homeCardLayoutKey) private var cardLayout: FleetCardLayout = .focus
    @Namespace private var cardSpace
    /// Each unit's lane at the last update, to tell which cards moved.
    @State private var lastLanes: [String: FleetLane] = [:]
    /// Cards that just changed lane, with the lane they left; cleared a few
    /// seconds later.
    @State private var movedFrom: [String: FleetLane] = [:]

    /// `presentsReview` opens with the Review sheet up: for the off-screen
    /// design capture, which cannot press the toolbar button.
    /// `selecting` opens with that unit's inspector up, for the same capture.
    init(
        model: AppModel, homeBoard: FleetHomeBoard, presentsReview: Bool = false, selecting: String? = nil,
        pendingMessageID: String? = nil, pendingUnitID: String? = nil
    ) {
        self.model = model
        self.homeBoard = homeBoard
        self.pendingMessageID = pendingMessageID
        self.pendingUnitID = pendingUnitID
        _decisionFeed = ObservedObject(wrappedValue: homeBoard.decisionFeed)
        _showsReview = State(initialValue: presentsReview)
        _selectedID = State(initialValue: selecting)
    }

    private var allWorks: [FleetWork] {
        homeBoard.works
    }

    /// What hides a finished result: tendd's record of Mark reviewed when the
    /// daemon keeps one, else this Mac's own marks (an older tendd).
    private var marks: FleetReviewMarks {
        var marks = reviewed
        marks.recorded = decisionFeed.reviewedKeys
        return marks
    }

    /// Mark reviewed: recorded by tendd, which then hides the result. Against
    /// a tendd that cannot record, a local mark hides it as before.
    private func markReviewed(_ work: FleetWork) {
        if decisionFeed.reviewedKeys != nil {
            let feed = decisionFeed
            let client = model.client
            let works = allWorks
            Task { await feed.recordLooksGood(work, client: client, works: works) }
            return
        }
        reviewed.markReviewed(work)
        reviewed.save(to: .standard)
        guard let target = FleetBoard.reviewTarget(work) else { return }
        let key = FleetBoard.reviewKey(work)
        let summary = FleetDecisionRecord.summary(work)
        let client = model.client
        Task {
            do {
                try await client.recordReviewed(target: target, key: key, summary: summary)
            } catch {
                TendLog.app.warning("recording a review failed: \(error.localizedDescription, privacy: .public)")
            }
        }
    }

    /// Hands this Mac's old review marks to tendd once it keeps the record,
    /// then forgets them. A failure leaves them for the next try.
    private func migrateMarksIfNeeded() {
        guard decisionFeed.reviewedKeys != nil, model.isConnected, !allWorks.isEmpty,
              !UserDefaults.standard.bool(forKey: FleetReviewMarks.migratedKey) else { return }
        guard !reviewed.marks.isEmpty else {
            UserDefaults.standard.set(true, forKey: FleetReviewMarks.migratedKey)
            return
        }
        guard !migrating else { return }
        migrating = true
        let feed = decisionFeed
        let client = model.client
        let marks = reviewed
        let works = allWorks
        Task {
            defer { migrating = false }
            guard await feed.migrate(marks, works: works, client: client) else { return }
            reviewed.clear()
            reviewed.save(to: .standard)
            UserDefaults.standard.set(true, forKey: FleetReviewMarks.migratedKey)
        }
    }

    var body: some View {
        let _ = TendPerf.count("home.body")
        VStack(spacing: 0) {
            if cardLayout == .focus { focusHeader } else { header }
            Divider()
            // Said here, not on the card: it has left Your turn by then.
            FleetDecisionOutcomes(feed: decisionFeed, open: openAgent)
            board
        }
        .background(TendSurfacePalette.workspace(for: colorScheme).ignoresSafeArea())
        .background(TendWindowVisibilityReader(board: homeBoard))
        .sheet(isPresented: Binding(get: { olderSelection != nil }, set: { if !$0 { olderSelection = nil } })) {
            if let olderSelection {
                TendOlderSheet(selection: olderSelection, suggested: suggestedOlder, perform: performOlder)
            }
        }
        .sheet(item: $approvalSeed) { seed in
            FleetApprovalRuleSheet(model: model, seed: seed)
        }
        .sheet(item: $revisionTarget) { target in
            ChangesRevisionView(repo: target.repo, revision: target.revision)
        }
        .sheet(isPresented: Binding(get: { changesUnitID != nil }, set: { if !$0 { changesUnitID = nil } })) {
            TaskChangesSheet(target: changesUnitID.flatMap { id in allWorks.first { $0.id == id } }.flatMap(changesTarget), model: model, taskStart: changesStart)
        }
        // The decisions are read by the board (`FleetDecisionPoller`), one
        // schedule for every Home and the rail's badge. The backlog and
        // the queue pause while the window is off screen and restart, with
        // a read at once, when it is shown again.
        .task(id: homeBoard.isVisible) {
            // Work planned with `tend work plan` shows up while Home is open.
            guard homeBoard.isVisible else { return }
            while !Task.isCancelled {
                await backlogFeed.load(model.client)
                try? await Task.sleep(for: FleetBacklogFeed.refreshEvery)
            }
        }
        .task(id: homeBoard.isVisible) {
            queueFeed.isActive = homeBoard.isVisible
            guard homeBoard.isVisible else { return }
            while !Task.isCancelled {
                await queueFeed.load(model.client)
                try? await Task.sleep(for: FleetQueueFeed.refreshEvery)
            }
        }
        .sheet(isPresented: $showsReview) {
            FleetReviewView(
                model: model,
                feed: decisionFeed,
                decisions: { decisions },
                decisionCard: { decisionCard($0, openRevision: $1) },
                works: { allWorks },
                marks: Binding(get: { marks }, set: { _ in }),
                draft: draftBinding,
                submit: { submit(for: $0) },
                open: open,
                markReviewed: { markReviewed($0) },
                send: { text, target in try await send(text, to: target) },
                ask: { prompt in try await model.client.askOneShot(prompt) }
            )
        }
        .sheet(isPresented: $showsLeftovers) {
            FleetLeftoversView(model: model)
        }
        .sheet(item: $quickLook) { target in
            let work = allWorks.first { work in
                (work.agents + work.helpers).contains { $0.id == target.agentID }
            }
            FleetQuickLookView(
                model: model,
                target: target,
                work: work,
                draft: draftBinding(work?.id ?? ""),
                submit: { if let work { submit(for: work.id) } },
                openFull: open
            )
        }
    }

    // MARK: - Header

    private var header: some View {
        HStack(spacing: 12) {
            Text("Home")
                .font(TendType.page)
            Spacer(minLength: 8)
            TendSegmented(selection: $cardLayout, options: FleetCardLayout.allCases) { layout in
                Text(Image(systemName: layout.systemImage)).accessibilityLabel(layout.title)
            }
            .help("Card layout: status emphasis or compact list")
            reviewButton
            filterMenu
            hostsButton
            FleetAutomationButton(model: model) { approvalSeed = FleetApprovalSeed() }
            startButton
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 12)
    }

    /// The waiting-first Home's header: how many wait, and one menu for the
    /// rest. A filter or a host that is not connected shows by itself, since
    /// either makes the list shorter than it should be.
    private var focusHeader: some View {
        let number = laneNumbers(activeWorks, decisions: decisions, marks: marks).0[.needsYou] ?? FleetLaneNumber(shown: 0)
        let filtered = hostFilter != nil || projectFilter != nil
        let offline = homeBoard.hosts.contains { $0.state != "online" }
        let review = FleetBoard.reviewQueue(allWorks, marks: marks, scope: reviewScope).count
        return HStack(spacing: 12) {
            Text(number.shown == 0 && !number.partial ? "Home" : "\(number.text) waiting for you")
                .font(TendType.page)
                .monospacedDigit()
            Spacer(minLength: 8)
            if filtered { filterMenu }
            if offline { hostsButton }
            Menu {
                Button(review > 0 ? "Review Results (\(review))" : "Review Results") { showsReview = true }
                    .keyboardShortcut("r", modifiers: [.command, .shift])
                Divider()
                Picker("Layout", selection: $cardLayout) {
                    ForEach(FleetCardLayout.allCases) { Text($0.title).tag($0) }
                }
                Menu("Filter") { filterPickers }
                Button("Hosts…") { showsHosts = true }
                Button("Automatic Answers…") { showsAutomation = true }
            } label: {
                Image(systemName: "ellipsis.circle")
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .fixedSize()
            .help("Review, layout, filter, hosts and automatic answers")
            .accessibilityIdentifier("tend.home.more")
            .popover(isPresented: Binding(get: { showsHosts && !offline }, set: { showsHosts = $0 }), arrowEdge: .bottom) { hostsPopover }
            .background {
                FleetAutomationAnchor(model: model, isPresented: $showsAutomation) { approvalSeed = FleetApprovalSeed() }
            }
            startButton
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 10)
    }

    private var startButton: some View {
        Button {
            model.presentStartTask()
        } label: {
            Label("Start task", systemImage: "play.fill")
        }
        .buttonStyle(.tendPrimary)
        .accessibilityIdentifier("tend.startTask.open")
        .disabled(!homeBoard.isConnected || homeBoard.isStartingWork)
    }

    /// Results the person asked for and has not reviewed, in the chosen
    /// range: the way to go through Finished quickly.
    private var reviewButton: some View {
        let count = FleetBoard.reviewQueue(allWorks, marks: marks, scope: reviewScope).count
        return Button {
            showsReview = true
        } label: {
            HStack(spacing: 5) {
                Image(systemName: "checklist")
                Text("Review")
                if count > 0 {
                    Text(verbatim: count > 99 ? "99+" : "\(count)")
                        .font(TendType.label.weight(.semibold))
                        .monospacedDigit()
                        .foregroundStyle(.white)
                        .lineLimit(1)
                        .fixedSize()
                        .padding(.horizontal, 5)
                        .background(Color.accentColor, in: Capsule())
                }
            }
        }
        .buttonStyle(.tendSecondary)
        .fixedSize()
        .keyboardShortcut("r", modifiers: [.command, .shift])
        .help("Review the results of work you asked for (⇧⌘R)")
    }

    /// Narrows the board to one host and/or one project.
    private var filterMenu: some View {
        let active = hostFilter != nil || projectFilter != nil
        return Menu {
            filterPickers
        } label: {
            Label(filterLabel, systemImage: active ? "line.3.horizontal.decrease.circle.fill" : "line.3.horizontal.decrease.circle")
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
        .foregroundStyle(active ? Color.accentColor : Color.primary)
        .help("Show one host or one project")
    }

    @ViewBuilder
    private var filterPickers: some View {
        let all = allWorks
        // Planned Work counts too: a project with only a plan can be picked.
        let planned = backlogFeed.shown(on: all)
        let hosts = Array(Set(all.flatMap(\.hostAliases) + (planned.isEmpty ? [] : [homeBoard.localHostAlias]))).sorted()
        let projects = Set(all.compactMap(\.project) + planned.map(\.project)
            + decisionFeed.decisions(model).compactMap(\.project)).sorted()
        let active = hostFilter != nil || projectFilter != nil
        Picker("Host", selection: $hostFilter) {
            Text("All hosts").tag(String?.none)
            ForEach(hosts, id: \.self) { Text($0).tag(String?.some($0)) }
        }
        Picker("Project", selection: $projectFilter) {
            Text("All projects").tag(String?.none)
            ForEach(projects, id: \.self) { Text($0).tag(String?.some($0)) }
        }
        if active {
            Divider()
            Button("Clear Filters") {
                hostFilter = nil
                projectFilter = nil
            }
        }
    }

    private var filterLabel: String {
        switch (hostFilter, projectFilter) {
        case (nil, nil): String(localized: "Filter")
        case (let host?, nil): host
        case (nil, let project?): project
        case (let host?, let project?): "\(project) · \(host)"
        }
    }

    private var hostsButton: some View {
        let hosts = homeBoard.hosts
        let online = hosts.filter { $0.state == "online" }.count
        return Button {
            showsHosts.toggle()
        } label: {
            HStack(spacing: 6) {
                Circle()
                    .fill(online == hosts.count ? Color.green : Color.orange)
                    .frame(width: 7, height: 7)
                Text("Hosts \(online)/\(hosts.count)")
                    .monospacedDigit()
            }
        }
        .buttonStyle(.tendGhost)
        .help("Host connections")
        .popover(isPresented: $showsHosts, arrowEdge: .bottom) {
            hostsPopover
        }
    }

    private var hostsPopover: some View {
        FleetHostsPopover(hosts: homeBoard.hosts, select: { host in
            showsHosts = false
            model.select(.host(host.alias))
        }, showLeftovers: {
            showsHosts = false
            showsLeftovers = true
        })
    }

    // MARK: - Board

    private var approvalSessions: [String: Set<String>] {
        var sessions: [String: Set<String>] = [:]
        if let queue = decisionFeed.queue {
            sessions[homeBoard.localHostAlias] = FleetTurnItem.approvalSessions(queue: queue)
        }
        for (host, queue) in decisionFeed.remoteQueues {
            sessions[host.alias] = FleetTurnItem.approvalSessions(queue: queue)
        }
        return sessions
    }

    /// The decisions Home shows under the same host and project filters as
    /// the cards: Your turn's, without FYIs and questions nobody can answer.
    private var decisions: [FleetDecision] {
        filteredDecisions.filter { $0.isYourTurn && shownIn($0.id, lane: "needs_you") }
    }

    /// Your turn's FYI group, under the same filters; nil when empty.
    private var fyiGroup: FleetFYIGroup? {
        return fyiGroup(
            FleetFYI.items(filteredDecisions).filter {
                shownIn($0.id, lane: "fyi") && decisionFeed.turn?.cards[$0.id]?.older != true
            }
        )
    }

    private func fyiGroup(_ items: [FleetDecision]) -> FleetFYIGroup? {
        guard !items.isEmpty else { return nil }
        let feed = decisionFeed
        let model = model
        return FleetFYIGroup(
            decisions: items,
            busy: feed.busy,
            failures: feed.failures,
            seen: { decision in Task { _ = await feed.seen(decision, model: model) } },
            later: { laterMenu($0.id) }
        )
    }

    private var filteredDecisions: [FleetDecision] {
        // `homeBoard.decisionsRevision` redraws Home for a new operator message
        // or asker; the feed caches the merge itself.
        decisionFeed.decisions(model).filter { decision in
            (hostFilter == nil || decision.host.alias == hostFilter)
                && (projectFilter == nil || decision.project == projectFilter)
        }
    }

    /// Your turn's Can't be answered group, under the same filters; nil
    /// when there is nothing in it (always from an older tendd).
    private var cantAnswerGroup: FleetCantAnswerGroup? {
        let folded = filteredDecisions.filter { $0.isUnanswerable && shownIn($0.id, lane: "needs_you") }
        let count = (hostFilter == nil && projectFilter == nil ? decisionFeed.turn?.counts.cantAnswer : nil)
            ?? FleetCantAnswer.count(
            listed: folded,
            exact: decisionFeed.turn == nil
                ? decisionFeed.unanswerableCounts(localHost: homeBoard.localHostAlias) : [:],
            host: hostFilter,
            filtered: projectFilter != nil
        )
        // An emptied group still shows the last Close all's report.
        guard count > 0 || decisionFeed.closeAllResult != nil else { return nil }
        let feed = decisionFeed
        let model = model
        return FleetCantAnswerGroup(
            decisions: folded,
            count: count,
            canKeep: feed.canKeep,
            canCloseAll: feed.canCloseAll,
            busy: feed.busy,
            failures: feed.failures,
            result: feed.closeAllResult,
            keep: { decision in Task { _ = await feed.keep(decision, model: model) } },
            closeAll: { decisions in Task { await feed.closeAll(decisions, model: model) } },
            dashboard: feed.dashboard,
            dismissResult: { feed.closeAllResult = nil },
            later: { laterMenu($0.id) }
        )
    }

    /// Planned Work under the same filters as the cards: this Mac's backlog,
    /// by its project.
    private var backlog: [TendWorkRecord] {
        guard hostFilter == nil || hostFilter == homeBoard.localHostAlias else { return [] }
        return backlogFeed.shown(on: allWorks).filter { record in
            projectFilter == nil || record.project == projectFilter
        }
    }

    private func openAgent(_ id: String) -> (() -> Void)? {
        model.hostedAgent(id: id).map { hosted in { open(hosted) } }
    }

    /// A decision card wired to the feed. `openRevision` is the sheet the
    /// card's host view presents Changes in.
    func decisionCard(_ decision: FleetDecision, autoLoadChanges: Bool = false, openRevision: @escaping (FleetRevisionTarget) -> Void) -> FleetDecisionCard {
        let asker = decision.askerAgentID.flatMap(model.hostedAgent(id:))
        return decisionFeed.card(
            decision, model: model, openRevision: openRevision,
            openAsker: asker.map { hosted in { open(hosted) } },
            autoLoadChanges: autoLoadChanges,
            accepted: acceptedTask(decision)
        )
    }

    /// After the person accepts one task's result on this Mac, its panel
    /// opens: that is where Create PR… and Clean up… are, and the card that
    /// was clicked leaves Your turn. Not when the person has since looked
    /// elsewhere, and never for another host's result.
    private func acceptedTask(_ decision: FleetDecision) -> (() -> Void)? {
        guard case .review = decision.source, decision.host.local, !decision.decidedElsewhere,
              let workspaceID = decision.workspaceID, !workspaceID.isEmpty,
              let workID = decision.workID, !workID.isEmpty else { return nil }
        let unit = "work:\(TendWorkIdentity(workspaceID: workspaceID, workID: workID).id)"
        let shown = selectedID
        return {
            guard selectedID == shown, allWorks.contains(where: { $0.id == unit }) else { return }
            selectedID = unit
        }
    }

    private func shownIn(_ id: String, lane: String) -> Bool {
        guard let turn = decisionFeed.turn else { return true }
        return turn.cards[id]?.lane == lane
    }

    @MainActor @Sendable private func performOlder(_ request: TendOlderRequest) async throws -> TendOlderOutcome {
        let outcome = try await model.client.homeOlder(request)
        if case .confirm = request {
            await decisionFeed.loadTurn(model.client)
            await decisionFeed.load(model.client)
            await model.refreshOperatorInbox(force: true)
        }
        return outcome
    }

    private func laterMenu(_ id: String) -> FleetLaterMenu? {
        guard let card = decisionFeed.turn?.cards[id], card.lane != "waiting_on_you" else { return nil }
        return FleetLaterMenu(deferred: card.lane == "deferred") { choice in
            Task { await decisionFeed.later(model.client, id: id, choice: choice) }
        }
    }

    /// The headers' numbers (COUNTS.md): what the filter leaves, and, while
    /// one is set, the whole board's beside it. A reviewed unit shown again
    /// never counts in Finished; how many there are comes second.
    private func laneNumbers(
        _ works: [FleetWork], decisions: [FleetDecision], marks: FleetReviewMarks
    ) -> ([FleetLane: FleetLaneNumber], reviewed: Int) {
        let shownCounts = FleetBoard.counts(works: works, decisions: decisions, marks: marks)
        let filtered = hostFilter != nil || projectFilter != nil
        let totals = filtered
            ? FleetBoard.counts(works: allWorks, decisions: decisionFeed.decisions(model), marks: marks)
            : shownCounts
        let partial = decisionFeed.turn.map { $0.counts.coverage == "partial" }
            ?? decisionFeed.isPartial(host: hostFilter, localHost: homeBoard.localHostAlias)
        // tendd's count, and the units it has not been asked about yet.
        let unread = { (works: [FleetWork]) in
            works.filter { $0.lane == .needsYou && decisionFeed.isUnread($0.id)
                && decisionFeed.showsInYourTurn($0, decisions: decisions) }.count
        }
        let turnCount = decisionFeed.turn.map { $0.counts.yourTurn + unread(filtered ? allWorks : works) }
        let numbers = Dictionary(uniqueKeysWithValues: FleetLane.allCases.map { lane in
            (lane, FleetLaneNumber(
                shown: lane == .needsYou && !filtered ? turnCount ?? shownCounts.count(lane) : shownCounts.count(lane),
                total: filtered ? (lane == .needsYou ? turnCount ?? totals.count(lane) : totals.count(lane)) : nil,
                partial: lane == .needsYou && partial
            ))
        })
        return (numbers, shownCounts.reviewed)
    }

    /// The units on the board under the filters, without what was put off.
    private var activeWorks: [FleetWork] {
        let decisions = decisions
        return FleetBoard.filter(allWorks, host: hostFilter, project: projectFilter)
            .filter { $0.lane != .needsYou || decisionFeed.showsInYourTurn($0, decisions: decisions) }
    }

    private var board: some View {
        let _ = TendPerf.count("home.board")
        let all = FleetBoard.filter(allWorks, host: hostFilter, project: projectFilter)
        let decisions = decisions
        let marks = marks
        let hidden = Set(all.lazy.filter { marks.hides($0) }.map(\.id))
        let activeWorks = activeWorks
        let works = showsReviewed ? activeWorks : activeWorks.filter { !hidden.contains($0.id) }
        let (numbers, hiddenCount) = laneNumbers(activeWorks, decisions: decisions, marks: marks)
        // A unit, or (picked from the compact list) a decision.
        let selected = all.first { $0.id == selectedID }
        let selectedDecision = selected == nil
            ? filteredDecisions.first { FleetTurnItem.decision($0).id == selectedID }
            : nil
        let shownID = selected?.id ?? selectedDecision.map { FleetTurnItem.decision($0).id }
        return GeometryReader { geometry in
            // Beside the board while all three lanes keep a readable width;
            // over the board in a narrower window.
            let floats = geometry.size.width < 1040
            ZStack(alignment: .trailing) {
                HStack(spacing: 0) {
                    lanes(works, turnWorks: all.filter { $0.lane == .needsYou }, decisions: decisions, numbers: numbers, reviewedCount: hiddenCount)
                        // While the panel floats over the board, the board is
                        // out of the accessibility tree. With it in, the
                        // panel's scroll area answered accessibility's hit
                        // test itself and never reached its controls, so
                        // XCTest and Voice Control could not press Create PR…,
                        // Commit Them or Clean up… where the mouse can. Close
                        // (or Esc) brings the board back.
                        .accessibilityHidden(shownID != nil && floats && cardLayout != .focus)
                    if shownID != nil, !floats, cardLayout != .focus {
                        Divider()
                        detailPanel(work: selected, decision: selectedDecision)
                            .frame(width: 400)
                            .transition(.move(edge: .trailing))
                    }
                }
                if shownID != nil, floats, cardLayout != .focus {
                    detailPanel(work: selected, decision: selectedDecision)
                        .frame(width: min(400, geometry.size.width - 40))
                        .background(.background)
                        .overlay(alignment: .leading) { Divider() }
                        .shadow(color: .black.opacity(0.18), radius: 14, x: -4)
                        .transition(.move(edge: .trailing))
                }
            }
        }
        .animation(.easeOut(duration: 0.18), value: shownID)
        // A decision opens in the panel only from the compact list; the
        // cards answer it in place.
        .onChange(of: cardLayout) { layout in
            // The waiting-first Home picks its own item; the board starts closed.
            if layout == .emphasis { selectedID = nil }
        }
        .task(id: pendingMessageID) {
            guard let pendingMessageID else { return }
            hostFilter = nil
            projectFilter = nil
            selectedID = "decision:human:\(pendingMessageID)"
            if model.pendingYourTurnMessageID == pendingMessageID {
                model.pendingYourTurnMessageID = nil
            }
        }
        .task(id: pendingUnitID) {
            guard let pendingUnitID else { return }
            if model.pendingHomeUnitID == pendingUnitID { model.pendingHomeUnitID = nil }
            // Back from answering a provider dialog: the task, whatever the
            // filters hide.
            hostFilter = nil
            projectFilter = nil
            selectedID = pendingUnitID
        }
        .onExitCommand { if cardLayout != .focus { selectedID = nil } }
        // Display filters hide units; they are not gone. Prune review marks
        // against the whole board.
        .onAppear { lastLanes = Dictionary(allWorks.map { ($0.id, $0.lane) }, uniquingKeysWith: { first, _ in first }) }
        .onChange(of: allWorks.map { "\($0.id)|\($0.lane.rawValue)" }) { _ in noteMoves() }
        .onChange(of: allWorks.map(\.id)) { ids in
            // Only a live board says a unit is gone; a disconnect is not.
            guard model.isConnected, !ids.isEmpty else { return }
            var pruned = reviewed
            pruned.prune(keeping: Set(ids))
            if pruned != reviewed { reviewed = pruned; reviewed.save(to: .standard) }
            migrateMarksIfNeeded()
        }
        .onChange(of: decisionFeed.reviewedKeys != nil) { _ in migrateMarksIfNeeded() }
    }

    /// Marks the cards that changed lane so they can show where they came
    /// from, and forgets the mark after a few seconds.
    private func noteMoves() {
        let works = allWorks
        let moves = FleetBoard.laneMoves(previous: lastLanes, current: works)
        lastLanes = Dictionary(works.map { ($0.id, $0.lane) }, uniquingKeysWith: { first, _ in first })
        guard animatesMoves, !moves.isEmpty else { return }
        movedFrom.merge(moves) { _, new in new }
        Task { @MainActor in
            try? await Task.sleep(nanoseconds: 4_000_000_000)
            // Not `withAnimation`: that animated the whole board for the
            // fade, every card redrawn each frame. Each card fades its own
            // mark (`FleetBoard.moveMarkAnimation`).
            for (id, lane) in moves where movedFrom[id] == lane { movedFrom[id] = nil }
        }
    }

    /// A draft for one of the unit's other waiting agents.
    private static func agentDraftKey(_ work: FleetWork, _ hosted: TendHostedAgent) -> String {
        "\(work.id)#\(hosted.id)"
    }

    @ViewBuilder
    private func detailPanel(work: FleetWork?, decision: FleetDecision?) -> some View {
        if let work {
            inspector(work)
        } else if let decision {
            let asker = decision.askerAgentID.flatMap(model.hostedAgent(id:))
            FleetDecisionDetail(
                decision: decision,
                card: decisionCard(decision, autoLoadChanges: true) { revisionTarget = $0 },
                openAsker: asker.map { hosted in { open(hosted) } },
                close: { selectedID = nil }
            )
            .id(decision.id)
        }
    }

    private func inspector(_ work: FleetWork) -> some View {
        FleetWorkInspector(
            model: model,
            work: work,
            isReviewed: marks.hides(work),
            close: { selectedID = nil },
            open: peek,
            openWork: { identity in model.select(.work(identity)) },
            draft: draftBinding(work.id),
            submit: { submit(for: work.id) },
            approveLikeThis: {
                var seed = FleetApprovalSeed(agent: work.focus)
                if case .work(let identity) = work.source { seed.work = identity }
                approvalSeed = seed
            },
            markReviewed: {
                markReviewed(work)
                selectedID = nil
            },
            agentDraft: { draftBinding(Self.agentDraftKey(work, $0)) },
            submitAgent: { submit(for: Self.agentDraftKey(work, $0)) },
            decisions: TaskResult.decisions(for: work, in: decisionFeed.decisions(model)),
            decisionCard: { decisionCard($0, autoLoadChanges: true) { revisionTarget = $0 } },
            // Resolved when the sheet opens: Home's body reads no model state.
            viewChanges: { start in
                changesStart = start
                changesUnitID = work.id
            }
        )
        .id(work.id)
    }

    /// Where a unit's full Changes module reads from: its Work, else the
    /// pane of the agent it names.
    private func changesTarget(_ work: FleetWork) -> ReviewTarget? {
        if case .work(let identity) = work.source,
           let group = model.workGroups.first(where: { $0.identity == identity }) {
            return .work(group)
        }
        guard let hosted = work.focus ?? work.agents.first,
              let id = TendAgentAttentionCenter.paneIdentity(for: hosted),
              let pane = model.executionSnapshot.watchPane(id: id) else { return nil }
        return .pane(pane)
    }

    /// Sends a unit's draft. The board owns the send, so it outlives the
    /// inspector and a second submission waits for the first to finish.
    private func submit(for workID: String) {
        guard var draft = drafts[workID], let submission = draft.begin() else { return }
        drafts[workID] = draft
        Task {
            var failure: String?
            do {
                try await send(submission.text, to: submission.target)
            } catch {
                failure = error.localizedDescription
            }
            guard var current = drafts[workID] else { return }
            current.finish(submission, error: failure)
            drafts[workID] = current.isIdle ? nil : current
        }
    }

    /// Types `text` into the agent the draft was written for, after checking
    /// that the same session is still at its pane, at the same question.
    private func send(_ text: String, to target: FleetReplyTarget) async throws {
        guard let hosted = model.hostedAgent(id: target.agentID) else {
            throw TendIPCError.server(FleetDecisionDelivery.movedOn)
        }
        let current = try await model.sendWords(text, to: target)
        // The words went to the agent; tendd records them as the decision.
        let question = current.agent?.awaitingReply?.question
            ?? allWorks.first { ($0.agents + $0.helpers).contains { $0.id == hosted.id } }?.headline
        await FleetDecisionRecord.recordInstruction(
            client: model.client,
            target: model.homeReviewTarget(for: hosted),
            reply: target.kind,
            sessionID: target.sessionID,
            waitSince: target.stateEnteredAt,
            question: question,
            text: text
        )
    }

    @ViewBuilder
    private func lanes(_ works: [FleetWork], turnWorks: [FleetWork], decisions: [FleetDecision], numbers: [FleetLane: FleetLaneNumber], reviewedCount: Int) -> some View {
        Group {
            // A decision read that failed keeps the lanes, so its warning
            // shows instead of an ordinary empty Home.
            // The queue is this Mac's, like the backlog.
            let queueIsShown = hostFilter == nil || hostFilter == homeBoard.localHostAlias
            let queued = queueIsShown ? queueFeed.shown : []
            let queueProblem = queueIsShown ? queueFeed.problem : nil
            // A decision queue not read whole is never an all-clear either:
            // Your turn says so where it would say nothing needs you.
            let partial = decisionFeed.turn.map { $0.counts.coverage == "partial" }
                ?? decisionFeed.isPartial(host: hostFilter, localHost: homeBoard.localHostAlias)
            let decisionNote = decisionFeed.laterProblem ?? decisionFeed.problem
                ?? (partial ? String(localized: "Some decisions could not be read, so there may be more.") : nil)
            let problem = decisionNote == nil && backlogFeed.problem == nil && queueProblem == nil ? 0 : 1
            let backlog = backlog
            let cantAnswer = cantAnswerGroup
            let fyi = fyiGroup
            let turn = decisionFeed.turn?.cards ?? [:]
            let older = decisions.filter { turn[$0.id]?.older == true }
            let olderFYI = FleetFYI.items(filteredDecisions).filter {
                turn[$0.id]?.lane == "fyi" && turn[$0.id]?.older == true
            }
            let overdue = decisions.filter { turn[$0.id]?.overdue == true }
            let deferred = filteredDecisions.filter { turn[$0.id]?.lane == "deferred" }.map(FleetTurnItem.decision)
                + turnWorks.filter { turn[$0.id]?.lane == "deferred" }.map(FleetTurnItem.work)
            let waiting = filteredDecisions.filter { turn[$0.id]?.lane == "waiting_on_you" }
            let account = turnWorks.filter { turn[$0.id]?.lane == "needs_account" }
            if FleetBoard.showsEmptyBoard(
                visible: works.count + decisions.count + deferred.count + waiting.count + account.count + backlog.count + queued.count
                    + olderFYI.count + problem + (cantAnswer == nil ? 0 : 1) + (fyi == nil ? 0 : 1),
                reviewed: reviewedCount
            ) {
                FleetEmptyBoard(
                    model: model, showSessions: queueIsShown,
                    clearFilter: hostFilter == nil && projectFilter == nil ? nil : {
                        hostFilter = nil
                        projectFilter = nil
                    }
                )
            } else if cardLayout == .focus {
                focusHome(
                    works: works, decisions: decisions, numbers: numbers,
                    note: decisionNote ?? backlogFeed.problem ?? queueProblem,
                    elsewhere: deferred.count + waiting.count + account.count + olderFYI.count + backlog.count + queued.count
                        + (fyi?.decisions.count ?? 0) + (cantAnswer?.count ?? 0),
                    needAccount: account.count
                )
            } else {
                HStack(alignment: .top, spacing: 12) {
                    // A failed backlog read shows its column with the reason.
                    if !backlog.isEmpty || backlogFeed.problem != nil {
                        FleetBacklogColumn(feed: backlogFeed, records: backlog) { record in
                            let feed = backlogFeed
                            let model = model
                            Task { await feed.start(record, model: model) }
                        }
                    }
                    // A failed or stuck queue shows its column with the reason.
                    if !queued.isEmpty || queueProblem != nil {
                        FleetQueueColumn(feed: queueFeed, items: queued, client: model.client)
                    }
                    ForEach(FleetLane.allCases) { lane in
                        FleetLaneColumn(
                            lane: lane,
                            works: works.filter { $0.lane == lane },
                            decisions: lane == .needsYou ? decisions : [],
                            number: numbers[lane],
                            decisionCard: { decisionCard($0) { revisionTarget = $0 } },
                            decisionProblem: lane == .needsYou ? decisionNote : nil,
                            cantAnswer: lane == .needsYou ? cantAnswer : nil,
                            fyi: lane == .needsYou ? fyi : nil,
                            olderAsks: lane == .needsYou ? older : [],
                            olderFYI: lane == .needsYou ? fyiGroup(olderFYI) : nil,
                            previewOlder: decisionFeed.turn?.bulkOlder == true ? { selection, preview in
                                suggestedOlder = preview
                                olderSelection = selection
                            } : nil,
                            suggestOlder: decisionFeed.turn?.olderSuggestions == true ? performOlder : nil,
                            dismissSeen: lane == .needsYou && decisionFeed.turn?.dismissSeen == true ? dismissSeen : nil,
                            performDismissSeen: { request in
                                Task {
                                    await dismissSeen.run(request) { try await model.client.homeDismissSeen($0) } reload: {
                                        await decisionFeed.loadTurn(model.client)
                                        await decisionFeed.load(model.client)
                                    }
                                }
                            },
                            waiting: lane == .needsYou ? waiting : [],
                            outside: { id in
                                guard let card = turn[id]?.outside else { return nil }
                                return TendOutsideAction(card: card) { target, date, note in
                                    try await model.client.setOutside(target, recheck: date, note: note)
                                    await decisionFeed.loadTurn(model.client)
                                    await decisionFeed.load(model.client)
                                }
                            },
                            triageCards: turn,
                            workProjectIDs: decisionFeed.turn?.workProjectIDs ?? [:],
                            refreshTriage: { action in
                                guard let current = try await model.client.homeTurn() else { throw TurnTriageUnavailable() }
                                return current.cards.values.filter {
                                    $0.lane == "needs_you" && action.allows(canWait: $0.canWaitOutside == true)
                                }.compactMap(\.triage)
                            },
                            closeStale: performOlder,
                            performTriage: { cards, action in
                                let receipts = try await model.client.homeTriage(cards, action: action)
                                await decisionFeed.loadTurn(model.client)
                                return receipts
                            },
                            overdue: lane == .needsYou ? overdue : [],
                            deferred: lane == .needsYou ? deferred : [],
                            account: lane == .needsYou ? account : [],
                            later: { laterMenu($0) },
                            selectedID: selectedID,
                            select: { id in selectedID = selectedID == id ? nil : id },
                            open: peek,
                            answerDialog: lane == .needsYou ? { model.answerProviderDialog($0) } : nil,
                            reviewedCount: lane == .finished ? reviewedCount : 0,
                            showsReviewed: $showsReviewed,
                            cardSpace: animatesMoves ? cardSpace : nil,
                            movedFrom: movedFrom,
                            layout: cardLayout,
                            approvalSessions: lane == .needsYou ? approvalSessions : [:]
                        )
                    }
                }
                .environment(\.fleetCardEmphasis, cardLayout == .emphasis)
                .contentTransition(.identity)
                .animation(
                    animatesMoves ? FleetBoard.moveAnimation : nil,
                    value: works.map { "\($0.id)|\($0.lane.rawValue)" }
                )
                .padding(16)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            }
        }
    }

    private func focusHome(
        works: [FleetWork], decisions: [FleetDecision], numbers: [FleetLane: FleetLaneNumber], note: String?, elsewhere: Int, needAccount: Int
    ) -> some View {
        // Possible helpers, empty sessions and results over a day old stay
        // on the board, where their rows say how many there are.
        let main = { (work: FleetWork) in !work.isProbableHelper && !work.isEmptySession }
        let marks = marks
        let finished = works.filter { $0.lane == .finished && main($0) && FleetBoard.isRecent($0) && !marks.hides($0) }
        let picked = FleetBoard.filter(allWorks, host: hostFilter, project: projectFilter).first { $0.id == selectedID }
        return FleetFocusHome(
            model: model,
            items: FleetBoard.yourTurn(works: works.filter { $0.lane == .needsYou }, decisions: decisions),
            note: note,
            running: works.filter { $0.lane == .running },
            runningNumber: numbers[.running]?.shown ?? 0,
            finished: finished,
            finishedNumber: numbers[.finished]?.shown ?? 0,
            elsewhere: elsewhere,
            needAccount: needAccount,
            filtered: hostFilter != nil || projectFilter != nil,
            picked: picked,
            pickedDecision: picked == nil ? filteredDecisions.first { FleetTurnItem.decision($0).id == selectedID } : nil,
            selectedID: $selectedID,
            showBoard: { cardLayout = .emphasis },
            open: open,
            later: laterMenu,
            decisionDetail: { decision in
                let asker = decision.askerAgentID.flatMap(model.hostedAgent(id:))
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        decisionCard(decision, autoLoadChanges: true) { revisionTarget = $0 }
                        if let asker {
                            Button("Open Agent") { open(asker) }.buttonStyle(.tendSecondary)
                        }
                    }
                    .frame(maxWidth: 760, alignment: .leading)
                    .padding(18)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .id(decision.id)
            },
            inspector: { inspector($0) },
            reply: { work in
                let draft = draftBinding(work.id)
                if FleetBoard.replyTarget(for: work) != nil || !draft.wrappedValue.isIdle {
                    FleetReplyField(work: work, draft: draft, submit: { submit(for: work.id) })
                }
            }
        )
    }

    private func draftBinding(_ workID: String) -> Binding<FleetReplyDraft> {
        Binding(
            get: { drafts[workID] ?? FleetReplyDraft() },
            set: { drafts[workID] = $0.isIdle ? nil : $0 }
        )
    }

    /// Open on the board: a quick look first, the full view from there.
    private func peek(_ hosted: TendHostedAgent) {
        quickLook = FleetQuickLookTarget(agentID: hosted.id)
    }

    /// An agent's pane when it has a live one, its agent editor otherwise.
    private func open(_ hosted: TendHostedAgent) {
        if let pane = TendAgentAttentionCenter.paneIdentity(for: hosted),
           model.executionSnapshot.watchPane(id: pane) != nil {
            model.selectWatchPane(pane)
        } else {
            model.select(.agent(hosted.id))
        }
    }
}

extension FleetHomeView: @MainActor Equatable {
    /// Home's inputs are its two objects; everything else it shows comes
    /// through their publishes or its own state. Without this, SwiftUI
    /// cannot compare the `@StateObject`/`@AppStorage` wrappers and
    /// re-evaluates Home whenever ContentView redraws (every model publish).
    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.model === rhs.model && lhs.homeBoard === rhs.homeBoard && lhs.pendingMessageID == rhs.pendingMessageID
            && lhs.pendingUnitID == rhs.pendingUnitID
    }
}

// MARK: - Lanes and cards

struct FleetLaneColumn: View {
    let lane: FleetLane
    let works: [FleetWork]
    /// The daemon's decisions, in Your turn only, among the Work cards by
    /// how long each waits.
    var decisions: [FleetDecision] = []
    /// The header's number (`FleetBoard.counts`); without one, the cards
    /// given.
    var number: FleetLaneNumber?
    var decisionCard: ((FleetDecision) -> FleetDecisionCard)?
    /// Why the decisions may be incomplete (a source tendd could not read).
    var decisionProblem: String?
    /// Questions nobody can answer, folded at the end of Your turn and not
    /// in its count.
    var cantAnswer: FleetCantAnswerGroup?
    /// Declared FYIs, after Your turn's entries and outside its number.
    var fyi: FleetFYIGroup?
    var olderAsks: [FleetDecision] = []
    var olderFYI: FleetFYIGroup?
    var previewOlder: (([TendOlderSelection], TendOlderOutcome?) -> Void)?
    var suggestOlder: (@MainActor (TendOlderRequest) async throws -> TendOlderOutcome)?
    var dismissSeen: TendDismissSeenModel?
    var performDismissSeen: (TendDismissRequest) -> Void = { _ in }
    var waiting: [FleetDecision] = []
    var outside: (String) -> TendOutsideAction? = { _ in nil }
    var triageCards: [String: FleetTurnSummary.Card] = [:]
    var workProjectIDs: [String: String] = [:]
    var refreshTriage: RefreshTurnTriage?
    var closeStale: (@MainActor (TendOlderRequest) async throws -> TendOlderOutcome)?
    var performTriage: PerformTurnTriage?
    var overdue: [FleetDecision] = []
    var deferred: [FleetTurnItem] = []
    var account: [FleetWork] = []
    var later: (String) -> FleetLaterMenu? = { _ in nil }
    let selectedID: String?
    let select: (String) -> Void
    let open: (TendHostedAgent) -> Void
    /// Answer in Agent, for a unit whose agent waits on a provider dialog
    /// (`TendDialogHandoff`).
    var answerDialog: ((TendHostedAgent) -> Void)?
    var reviewedCount = 0
    @Binding var showsReviewed: Bool
    /// Set when cards should glide between lanes.
    var cardSpace: Namespace.ID?
    var movedFrom: [String: FleetLane] = [:]
    var layout: FleetCardLayout = .emphasis
    var approvalSessions: [String: Set<String>] = [:]
    @State private var collapsedTurn: Set<String> = []
    @State private var batch: TurnTriageSelection?
    @State private var turnFilter: TurnFilter = .all
    @State private var showsEarlier = false
    @State private var showsProbable = false
    @State private var showsEmpty = false
    @Environment(\.colorScheme) private var colorScheme

    /// Where a card folds outside Your turn, each in exactly one row, so a
    /// row's count is what opening it shows: a possible helper first, then
    /// an empty session, then (in Finished) Earlier: every unit whose last
    /// turn was over a day ago, idle over a week included (tendd's
    /// `finished_earlier`). Folded only, never closed.
    private enum Fold { case probable, empty, earlier }

    private func fold(_ work: FleetWork) -> Fold? {
        guard lane != .needsYou else { return nil }
        if work.isProbableHelper { return .probable }
        if work.isEmptySession { return .empty }
        if lane == .finished {
            switch FleetBoard.ageGroup(work) {
            case .recent: break
            case .older, .stale: return .earlier
            }
        }
        return nil
    }

    private var shown: [FleetWork] {
        works.filter { work in
            switch fold(work) {
            case .probable: showsProbable
            case .empty: showsEmpty
            case .earlier: showsEarlier
            case nil: true
            }
        }
    }

    private var emptyCount: Int { works.filter { fold($0) == .empty }.count }
    private var probableCount: Int { works.filter { fold($0) == .probable }.count }
    private var earlierCount: Int { works.filter { fold($0) == .earlier }.count }

    private var title: String { lane.title }

    private var headerNumber: FleetLaneNumber {
        number ?? FleetLaneNumber(shown: works.count + decisions.count)
    }

    /// The hint, and what the number leaves out: the filter's narrowing is
    /// in the number itself, a partial read is said here.
    private var headerHelp: String {
        guard headerNumber.partial else { return subtitle }
        return subtitle + "\n" + String(localized: "Some decisions could not be read, so there may be more.")
    }

    private var subtitle: String {
        switch lane {
        case .needsYou: String(localized: "Decide or review")
        case .running: String(localized: "Agents are on it")
        case .finished: String(localized: "Agent results and decisions")
        }
    }

    private func matches(_ item: FleetTurnItem) -> Bool {
        turnFilter.includes(item.category(approvalSessions: approvalSessions))
    }

    private var empty: String {
        switch lane {
        case .needsYou: String(localized: "Nothing needs you right now.")
        case .running: String(localized: "No agent is working.")
        case .finished: String(localized: "No recent activity.")
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            // The lane's state dot, its name and count. The hint sentence is
            // the header's help and accessibility hint, not a line that
            // repeats on every view (docs/proposals/MAC_DESIGN.md).
            HStack(alignment: .center, spacing: TendSpace.s) {
                Circle()
                    .fill(lane.tint)
                    .frame(width: 7, height: 7)
                    .accessibilityHidden(true)
                Text(title)
                    .font(TendType.section)
                    .foregroundStyle(TendInk.label(colorScheme))
                Text(verbatim: headerNumber.text)
                    .font(TendType.detail.weight(.medium))
                    .monospacedDigit()
                    .foregroundStyle(TendInk.secondary(colorScheme))
                Spacer(minLength: 4)
            }
            .help(headerHelp)
            .accessibilityElement(children: .combine)
            .accessibilityHint(headerHelp)
            .padding(.horizontal, 12)
            .padding(.top, 10)
            .padding(.bottom, 8)
            if lane == .needsYou {
                Picker("Your turn", selection: $turnFilter) {
                    ForEach(TurnFilter.allCases) { filter in Text(filter.title).tag(filter) }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .padding(.horizontal, 10)
                .padding(.bottom, 6)
            }
            ScrollView {
                LazyVStack(spacing: layout == .compact ? 2 : 8) {
                    if let decisionProblem {
                        Label(decisionProblem, systemImage: "exclamationmark.circle")
                            .font(TendType.meta)
                            .foregroundStyle(TendInk.state(.orange, colorScheme))
                            .lineLimit(3)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.horizontal, 4)
                    }
                    if works.isEmpty && decisions.isEmpty && deferred.isEmpty && account.isEmpty && waiting.isEmpty {
                        Text(empty)
                            .font(TendType.detail)
                            .foregroundStyle(TendInk.secondary(colorScheme))
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 24)
                    }
                    if lane == .needsYou {
                        // Decisions and waiting units in one list, the
                        // longest wait first.
                        let olderAsks = self.olderAsks.filter { matches(.decision($0)) }
                        let overdue = self.overdue.filter { matches(.decision($0)) }
                        let deferred = self.deferred.filter(matches)
                        let waiting = self.waiting.filter { matches(.decision($0)) }
                        let account = self.account.filter { matches(.work($0)) }
                        let olderIDs = Set(olderAsks.map(\.id))
                        let items = FleetBoard.yourTurn(
                            works: shown, decisions: decisionCard == nil ? [] : decisions.filter { !olderIDs.contains($0.id) }
                        ).filter(matches)
                        let groups = FleetBoard.byProject(items, cards: triageCards, workProjectIDs: workProjectIDs)
                        if turnFilter != .all && items.isEmpty && olderAsks.isEmpty
                            && overdue.isEmpty && deferred.isEmpty && account.isEmpty && waiting.isEmpty
                            && !(works.isEmpty && decisions.isEmpty && self.deferred.isEmpty && self.account.isEmpty) {
                            Text("No matching decisions")
                                .font(TendType.detail)
                                .foregroundStyle(TendInk.secondary(colorScheme))
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 24)
                        }
                        let selectable = items + olderAsks.map(FleetTurnItem.decision)
                        let stale = selectable.filter { triageCards[$0.cardID]?.stale == true }
                        if !stale.isEmpty {
                            Button("Stale (\(stale.count))…") {
                                selectBatch(stale, title: String(localized: "Stale"), stale: true)
                            }
                        }
                        if items.count > 1 || !olderAsks.isEmpty, selectable.contains(where: { triageCards[$0.cardID]?.triage != nil }) {
                            Button("Select cards…") { selectBatch(selectable, title: String(localized: "Your turn")) }
                        }
                        ForEach(groups) { group in
                            let hosts = Dictionary(grouping: group.items, by: \.triageHost)
                            ForEach(hosts.keys.sorted(), id: \.self) { host in
                                let items = hosts[host] ?? []
                                let project = group.isSystem ? String(localized: "From tend itself") : group.project ?? String(localized: "No project")
                                let key = group.id + "\u{0}" + host
                                HStack {
                                    Button {
                                        if !collapsedTurn.insert(key).inserted { collapsedTurn.remove(key) }
                                    } label: {
                                        Label("\(project) · \(host) (\(items.count))", systemImage: collapsedTurn.contains(key) ? "chevron.right" : "chevron.down")
                                    }
                                    Spacer()
                                    if items.contains(where: { triageCards[$0.cardID]?.triage != nil }) {
                                        Button("Triage group…") { selectBatch(items, title: "\(project) · \(host)") }
                                    }
                                }
                                .buttonStyle(.borderless)
                                .font(.caption)
                                if !collapsedTurn.contains(key) {
                                    ForEach(items) { item in turnCard(item) }
                                }
                            }
                        }
                        let olderFYI = turnFilter == .all ? self.olderFYI : nil
                        let olderItems = olderAsks + (olderFYI?.decisions ?? [])
                        if !waiting.isEmpty {
                            DisclosureGroup("Waiting on you (\(waiting.count))") {
                                ForEach(waiting) { turnCard(.decision($0)) }
                            }
                        }
                        let selection = olderItems.map { decision in
                            switch decision.source {
                            case .humanRequest(let id): TendOlderSelection(host: decision.host.alias, id: id)
                            case .review(let item): TendOlderSelection(host: decision.host.alias, id: item.id)
                            }
                        }
                        if let suggestOlder, selection.count >= 5 {
                            TendOlderSuggestion(selection: selection, perform: suggestOlder, review: { previewOlder?(selection, $0) })
                        }
                        if let dismissSeen {
                            TendDismissSeenRow(
                                model: dismissSeen,
                                targets: olderItems.compactMap { triageCards[$0.id]?.dismissTarget },
                                perform: performDismissSeen
                            )
                        }
                        if !olderItems.isEmpty {
                            DisclosureGroup("Older (\(olderItems.count))") {
                                if let previewOlder {
                                    Button("Close up to \(olderItems.count)…") {
                                        previewOlder(selection, nil)
                                    }
                                    .buttonStyle(.tendGhost)
                                }
                                ForEach(olderAsks) { turnCard(.decision($0)) }
                                olderFYI
                            }
                        }
                        if !deferred.isEmpty || !overdue.isEmpty {
                            DisclosureGroup("Overdue/Deferred (\(deferred.count + overdue.count))") {
                                if !overdue.isEmpty {
                                    Text("Overdue").font(TendType.label)
                                    ForEach(overdue) { turnCard(.decision($0)) }
                                }
                                if !deferred.isEmpty {
                                    Text("Later").font(TendType.label)
                                    ForEach(deferred) { turnCard($0) }
                                }
                            }
                        }
                        if !account.isEmpty {
                            DisclosureGroup("Needs account (\(account.count))") {
                                ForEach(account) { turnCard(.work($0)) }
                            }
                        }
                        if turnFilter == .all {
                            if let fyi { fyi }
                            if let cantAnswer { cantAnswer }
                        }
                    } else {
                        let groups = FleetBoard.byProject(shown, workProjectIDs: workProjectIDs)
                        ForEach(groups) { group in
                            if groups.count > 1 {
                                FleetProjectHeader(project: group.project, count: group.works.count)
                            }
                            ForEach(group.works) { work in
                                workCard(work)
                            }
                        }
                    }
                    // The rows in fold order, as on the web and iOS.
                    if probableCount > 0 {
                        Button(showsProbable
                            ? String(localized: "Hide possible helpers")
                            : String(localized: "\(probableCount) possible helper sessions")) {
                            showsProbable.toggle()
                        }
                        .buttonStyle(.tendGhost)
                        .controlSize(.small)
                        .padding(.top, 2)
                        .help("Sessions whose prompt hands over a tend request; who asked is not confirmed")
                    }
                    if emptyCount > 0 {
                        Button(showsEmpty
                            ? String(localized: "Hide empty sessions")
                            : String(localized: "\(emptyCount) empty sessions")) {
                            showsEmpty.toggle()
                        }
                        .buttonStyle(.tendGhost)
                        .controlSize(.small)
                        .padding(.top, 2)
                        .help("Agents that were opened but never given a task")
                    }
                    if earlierCount > 0 {
                        Button(showsEarlier
                            ? String(localized: "Hide earlier")
                            : String(localized: "Earlier (\(earlierCount))")) {
                            showsEarlier.toggle()
                        }
                        .buttonStyle(.tendGhost)
                        .controlSize(.small)
                        .monospacedDigit()
                        .padding(.top, 2)
                        .help("Agents whose last turn was more than a day ago")
                    }
                    if reviewedCount > 0 || (lane == .finished && showsReviewed) {
                        Button(showsReviewed ? String(localized: "Hide reviewed") : String(localized: "Show \(reviewedCount) reviewed")) {
                            showsReviewed.toggle()
                        }
                        .buttonStyle(.tendGhost)
                        .controlSize(.small)
                        .padding(.top, 2)
                    }
                }
                .padding(.horizontal, 8)
                .padding(.bottom, 10)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .background(TendSurface.lane(colorScheme), in: RoundedRectangle(cornerRadius: TendRadius.lane, style: .continuous))
        .sheet(item: $batch) { selection in
            if let refreshTriage, let performTriage {
                TurnTriageSheet(selection: selection, refresh: refreshTriage, close: closeStale, perform: performTriage)
            }
        }
    }

    private func selectBatch(_ items: [FleetTurnItem], title: String, stale: Bool = false) {
        let cards = items.compactMap { item -> TurnTriageRow? in
            guard let card = triageCards[item.cardID], let target = card.triage else { return nil }
            return TurnTriageRow(target: target, title: item.triageTitle, canWait: card.canWaitOutside == true, canClose: card.staleClose == true)
        }
        batch = TurnTriageSelection(title: title, cards: cards, stale: stale)
    }

    @ViewBuilder
    private func turnCard(_ item: FleetTurnItem) -> some View {
        VStack(alignment: .trailing, spacing: 3) {
            if let wake = triageCards[item.cardID]?.snoozeWake { Text(verbatim: wake.label).font(.caption) }
            switch item {
            case .decision(let decision):
                if layout == .compact {
                    FleetCompactRow(decision: decision, isSelected: item.id == selectedID) { select(item.id) }
                } else {
                    decisionCard?(decision)
                }
                outside(decision.id)
                later(decision.id)
            case .work(let work):
                workCard(work)
                if let answerDialog, let target = TendDialogHandoff.target(work) {
                    // One step to the provider's dialog, typing; Tend
                    // returns to this task once it is answered (C9-B).
                    Button("Answer in Agent") { answerDialog(target) }
                        .buttonStyle(.tendPrimary)
                        .controlSize(.small)
                        .help("Open the agent's terminal at the dialog, ready to type; Tend returns here when it is answered")
                        .accessibilityIdentifier("tend.home.answerDialog")
                }
                later(work.id)
            }
        }
    }

    @ViewBuilder
    private func workCard(_ work: FleetWork) -> some View {
        switch layout {
        case .focus, .emphasis:
            FleetWorkCard(
                work: work,
                isSelected: work.id == selectedID,
                select: { select(work.id) },
                movedFrom: movedFrom[work.id]
            )
            .modifier(FleetCardMotion(id: work.id, space: cardSpace))
        case .compact:
            FleetCompactRow(work: work, isSelected: work.id == selectedID, movedFrom: movedFrom[work.id]) {
                select(work.id)
            }
            .modifier(FleetCardMotion(id: work.id, space: cardSpace))
        }
    }
}

/// A project's name over its units in a lane.
struct FleetProjectHeader: View {
    let project: String?
    let count: Int
    /// tendd's own items rather than a project.
    var isSystem = false

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: isSystem ? "gearshape" : "folder")
                .font(TendType.meta)
            Text(isSystem ? String(localized: "From tend itself") : project ?? String(localized: "No project"))
                .font(TendType.label.weight(.semibold))
                .lineLimit(1)
            Text("\(count)")
                .font(TendType.meta)
                .monospacedDigit()
                .foregroundStyle(.tertiary)
            Spacer(minLength: 0)
        }
        .foregroundStyle(.secondary)
        .padding(.horizontal, 4)
        .padding(.top, 6)
        .accessibilityElement(children: .combine)
    }
}

/// One segment per stage, coloured by its state, with the current stage
/// named under it. The current stage's segment is also taller, so colour is
/// not the only cue, and VoiceOver reads name, state and count together.
struct FleetStageBar: View {
    let work: FleetWork
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        let current = work.currentStageIndex
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .center, spacing: 3) {
                ForEach(Array(work.stages.enumerated()), id: \.offset) { index, stage in
                    Capsule()
                        .fill(stage.state == .waiting ? TendInk.track(colorScheme) : stage.state.color)
                        .frame(height: index == current ? 6 : 4)
                }
            }
            .frame(height: 6)
            if let index = current {
                HStack {
                    // Inherits the row's secondary ink: a second .secondary
                    // here would dim it to 2:1.
                    Text(work.stages[index].name)
                        .fontWeight(.medium)
                    Spacer()
                    if work.stages.count > 1 {
                        Text("\(work.doneStageCount)/\(work.stages.count)")
                            .monospacedDigit()
                    }
                }
                .font(TendType.meta)
                .foregroundStyle(TendInk.secondary(colorScheme))
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(accessibilityText)
    }

    private var accessibilityText: String {
        guard let index = work.currentStageIndex else {
            return work.stages.map(\.state.label).joined(separator: ", ")
        }
        let stage = work.stages[index]
        return work.stages.count > 1
            ? "\(stage.name), \(stage.state.label), \(work.doneStageCount)/\(work.stages.count)"
            : "\(stage.name), \(stage.state.label)"
    }
}

extension FleetWorkStage.State {
    var color: Color {
        switch self {
        case .done: .green
        case .running: .blue
        case .needsYou: .orange
        case .waiting: Color.secondary.opacity(0.25)
        }
    }

    var label: String {
        switch self {
        case .done: String(localized: "Done")
        case .running: String(localized: "Working")
        case .needsYou: String(localized: "Your turn")
        case .waiting: String(localized: "Waiting")
        }
    }
}

// MARK: - Inspector

private struct FleetWorkInspector: View {
    @ObservedObject var model: AppModel

    let work: FleetWork
    let isReviewed: Bool
    let close: () -> Void
    let open: (TendHostedAgent) -> Void
    let openWork: (TendWorkIdentity) -> Void
    @Binding var draft: FleetReplyDraft
    let submit: () -> Void
    let approveLikeThis: () -> Void
    let markReviewed: () -> Void
    /// Drafts and sends for the unit's other waiting agents, kept by the
    /// board like the unit's own.
    let agentDraft: (TendHostedAgent) -> Binding<FleetReplyDraft>
    let submitAgent: (TendHostedAgent) -> Void
    /// The unit's own decisions: its questions and reported results.
    let decisions: [FleetDecision]
    let decisionCard: (FleetDecision) -> FleetDecisionCard
    let viewChanges: ((TaskStart?) -> Void)?

    /// Finished, with a question or a reported result still open.
    private var decidesFirst: Bool {
        work.lane == .finished && decisions.contains(where: \.isYourTurn)
    }

    /// The field for another instruction, opened beside an open decision.
    @State private var instructs = false

    private var workGroup: TendWorkGroup? {
        guard case .work(let identity) = work.source else { return nil }
        return model.workGroups.first { $0.identity == identity }
    }

    /// Finishing goes to the host that holds the Work's record, never a
    /// guess: the owner when the board knows it (the one host whose tendd
    /// lists the Work's Run, even with every pane closed), else the one
    /// host among the Run hosts and the task's own agents' hosts that says
    /// it holds the record while every other says it holds none. Helpers
    /// on other hosts are never asked.
    private var finishRow: ((String) -> TaskFinishRow)? {
        guard case .work(let identity) = work.source else { return nil }
        if let owner = work.ownerHost {
            return { [model] refresh in TaskFinishRow(identity: identity, model: model, refresh: refresh, host: owner) }
        }
        let candidates = work.ownerCandidates
        if candidates.isEmpty {
            // This Mac's own Run, before Fleet names this host.
            guard work.hasLocalRun else { return nil }
            return { [model] refresh in TaskFinishRow(identity: identity, model: model, refresh: refresh) }
        }
        return { [model] refresh in
            TaskFinishRow(identity: identity, model: model, refresh: refresh, candidates: candidates)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .top, spacing: 8) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(work.title)
                        .font(TendType.page)
                        .fixedSize(horizontal: false, vertical: true)
                    if case .work(let identity) = work.source {
                        Text("Project · \(identity.workspaceID)")
                            .font(TendType.meta)
                            .foregroundStyle(.secondary)
                    } else {
                        Text([work.repo, work.hostAliases.joined(separator: ", ")].compactMap { $0 }.joined(separator: " · "))
                            .font(TendType.meta)
                            .foregroundStyle(.secondary)
                    }
                }
                Spacer(minLength: 4)
                Button(action: close) {
                    Image(systemName: "xmark")
                }
                .buttonStyle(.tendGhost)
                .help("Close")
                .keyboardShortcut(.cancelAction)
            }
            .padding(16)
            Divider()
            // Create PR…'s preview opens below the fold: the finish row
            // scrolls it into view through this.
            TaskFinishScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    if work.lane == .finished {
                        HStack(spacing: 8) {
                            if decidesFirst {
                                Label("Waiting for your decision", systemImage: "exclamationmark.circle")
                            } else {
                                Label("Finished", systemImage: "checkmark.circle")
                            }
                            if isReviewed { Label("Reviewed", systemImage: "checkmark.seal") }
                        }
                        .font(TendType.meta)
                        .foregroundStyle(.secondary)
                    }
                    // A result waiting for a decision is the one thing to do
                    // here; what the agent said last comes after it.
                    if !decidesFirst { now }
                    TaskResultSection(
                        source: TaskResult.changesSource(for: work),
                        work: TaskResult.localWork(work),
                        activity: TaskResult.activity(work.agents),
                        decisions: decisions,
                        card: decisionCard,
                        viewChanges: viewChanges,
                        model: model,
                        runGroup: workGroup,
                        finish: finishRow
                    )
                    if decidesFirst { now }
                    // One stage is the agent listed right below, unless that
                    // agent has not started.
                    if work.stages.count > 1 || work.stages.count > work.agents.count {
                        section("Stages") {
                            VStack(alignment: .leading, spacing: 0) {
                                ForEach(Array(work.stages.enumerated()), id: \.offset) { index, stage in
                                    FleetStageRow(stage: stage, isLast: index == work.stages.count - 1)
                                }
                            }
                        }
                    }
                    section("Agents") {
                        VStack(alignment: .leading, spacing: 8) {
                            ForEach(work.agents) { hosted in agentRow(hosted) }
                        }
                    }
                    if !work.helpers.isEmpty {
                        section("Helpers") {
                            VStack(alignment: .leading, spacing: 8) {
                                Text("Sessions other agents started to help with this work.")
                                    .font(TendType.meta)
                                    .foregroundStyle(.secondary)
                                ForEach(work.helpers) { hosted in agentRow(hosted) }
                            }
                        }
                    }
                }
                .padding(16)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    @ViewBuilder
    private var now: some View {
        let tint: Color = switch work.lane {
        case .needsYou: .orange
        case .running: .blue
        case .finished: .green
        }
        VStack(alignment: .leading, spacing: 10) {
            // Under the result it reported, that it said nothing else only
            // reads as if there were no result.
            if !(decidesFirst && finishedSilently) {
                Text(laneTitle)
                    .font(TendType.label.weight(.semibold))
                    .foregroundStyle(tint)
                Text(finishedSilently ? String(localized: "Its turn ended without a message.") : FleetScreenQuestions.headline(work))
                    .font(TendType.body.weight(work.lane == .needsYou ? .semibold : .regular))
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
            if work.lane == .needsYou, let focus = work.focus {
                FleetAskedContext(agent: focus.agent)
            }
            if work.handledLimit {
                Label("Rate limited · the limit policy will resume it", systemImage: "arrow.triangle.2.circlepath")
                    .font(TendType.meta)
                    .foregroundStyle(.secondary)
            }
            if FleetBoard.inBackground(work) {
                Label("In background", systemImage: "clock.arrow.circlepath")
                    .font(TendType.meta)
                    .foregroundStyle(.secondary)
                    .help("What the agent left running when its turn ended. It goes on by itself when that finishes.")
            }
            if work.lane == .needsYou, let focus = work.focus,
               FleetBlockerAction.canControl(focus, model: model)
                   || (model.isConnected && focus.host.local && FleetChoicePanel<EmptyView>.providerWait(focus)),
               focus.pane != nil || FleetChoicePanel<EmptyView>.providerWait(focus),
               ["waiting_input", "waiting_choice"].contains(focus.agent.state) {
                // The screen decides: option buttons for a choice, the answer
                // field for a question that takes words.
                FleetChoicePanel(model: model, hosted: focus) {
                    if FleetBoard.replyTarget(for: work) != nil || !draft.isIdle {
                        FleetReplyField(work: work, draft: $draft, submit: submit)
                    }
                }
                .id(focus.id)
            } else if work.focus.map({ FleetBlockerAction.canControl($0, model: model) }) == true,
                      FleetBoard.replyTarget(for: work) != nil || !draft.isIdle {
                if decidesFirst, !instructs, draft.isIdle {
                    Button("Give another instruction…") { instructs = true }
                        .buttonStyle(.tendGhost)
                } else {
                    FleetReplyField(work: work, draft: $draft, submit: submit)
                }
            }
            if work.lane == .needsYou {
                if let focus = work.focus {
                    FleetBlockerAction(model: model, hosted: focus, open: open)
                } else {
                    Text(BlockerHandoff.inspectRun.instruction)
                        .font(TendType.meta)
                }
            }
            let others = FleetBoard.waiting(work).filter { $0.id != work.focus?.id }
            if work.lane == .needsYou, !others.isEmpty {
                // One unit, several agents asking: each answers on its own.
                VStack(alignment: .leading, spacing: 10) {
                    Text("Also waiting on you")
                        .font(TendType.label.weight(.semibold))
                        .foregroundStyle(.orange)
                    ForEach(others) { hosted in
                        FleetWaitingAgent(model: model, hosted: hosted, open: open) {
                            FleetReplyField(
                                work: work,
                                draft: agentDraft(hosted),
                                submit: { submitAgent(hosted) },
                                agent: hosted
                            )
                        }
                    }
                }
                .padding(.top, 4)
            }
            HStack(spacing: 8) {
                if work.lane != .needsYou, let focus = work.focus {
                    Button(focus.pane == nil ? "Open Agent" : "Open Pane") { open(focus) }
                        .buttonStyle(FleetBoard.reply(for: work) == nil ? .tendPrimary : .tendSecondary)
                }
                if case .work(let identity) = work.source {
                    Button("Task details") { openWork(identity) }
                        .buttonStyle(.tendSecondary)
                }
                if FleetBoard.choosesInPane(work), work.focus.map({
                    FleetBlockerAction.canControl($0, model: model)
                        && FleetApprovalRules.supportedKinds.contains($0.agent.kind)
                        && !FleetChoicePanel<EmptyView>.providerWait($0)
                }) == true {
                    Button("Always Approve This Command…", action: approveLikeThis)
                        .buttonStyle(.tendGhost)
                        .help("Write a rule so Tend approves this command on its own")
                }
                // The open decision is what clears a unit that has one.
                if work.lane == .finished && !isReviewed && !decidesFirst {
                    Spacer(minLength: 0)
                    Button(action: markReviewed) {
                        Label("Mark reviewed", systemImage: "checkmark")
                    }
                    .buttonStyle(.tendGhost)
                    .help("Set this aside until it changes again")
                }
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(tint.opacity(0.1), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(tint.opacity(0.45)))
    }

    private func agentRow(_ hosted: TendHostedAgent) -> some View {
        HStack(spacing: 8) {
            AgentStatusTag(status: hosted.agent.status, showsLabel: false)
            TendAgentLogo(kind: hosted.agent.kind, size: 18)
            VStack(alignment: .leading, spacing: 1) {
                Text(FleetBoard.owner(hosted))
                    .font(TendType.body.weight(.medium))
                Text(hosted.agent.status.label())
                    .font(TendType.meta)
                    .foregroundStyle(.secondary)
            }
            Spacer(minLength: 4)
            Button("Open") { open(hosted) }
                .buttonStyle(.tendSecondary)
                .controlSize(.small)
        }
    }

    /// Only the agent's state to show, which says nothing about a result.
    private var finishedSilently: Bool {
        work.lane == .finished && work.focus?.agent.state == "idle" && work.headline == work.focus?.agent.status.label()
    }

    private var laneTitle: String {
        switch work.lane {
        case .needsYou: String(localized: "Needs your decision")
        case .running: String(localized: "Now")
        case .finished: String(localized: "Last result")
        }
    }

    private func section<Content: View>(_ title: LocalizedStringKey, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title)
                .font(TendType.label.weight(.semibold))
                .foregroundStyle(.secondary)
                .textCase(.uppercase)
            content()
        }
    }
}

/// Answer an agent's question, or send a finished unit back to work. The
/// draft is the board's, bound to the question it was written for; shared
/// by the inspector and the quick look.
struct FleetReplyField: View {
    let work: FleetWork
    @Binding var draft: FleetReplyDraft
    let submit: () -> Void
    /// The agent the field answers when it is not the unit's reply target:
    /// another agent in the unit waiting for words.
    var agent: TendHostedAgent?

    private var currentTarget: FleetReplyTarget? {
        guard let agent else { return FleetBoard.replyTarget(for: work) }
        let answers: Bool
        if case .asked = agent.agent.status { answers = true } else { answers = agent.agent.state == "waiting_input" }
        return answers ? FleetReplyTarget(kind: .answer, agent: agent) : nil
    }

    /// Text written for a question the unit has moved past.
    private var isStale: Bool {
        guard let target = draft.target, draft.hasText else { return false }
        return target != currentTarget
    }

    var body: some View {
        let kind = (isStale ? nil : draft.target?.kind) ?? currentTarget?.kind ?? .answer
        VStack(alignment: .leading, spacing: 6) {
            if isStale, let target = draft.target {
                VStack(alignment: .leading, spacing: 6) {
                    Label("Written for an earlier question from \(target.owner). It was not sent.", systemImage: "exclamationmark.triangle.fill")
                        .font(TendType.meta)
                        .foregroundStyle(.orange)
                        .fixedSize(horizontal: false, vertical: true)
                    HStack(spacing: 8) {
                        if let current = currentTarget {
                            Button(String(localized: "Use for \(current.owner)")) {
                                draft.retarget(current)
                            }
                            .buttonStyle(.tendSecondary)
                            .controlSize(.small)
                        }
                        Button("Discard", role: .destructive) {
                            draft.discard()
                        }
                        .buttonStyle(.tendGhost)
                        .controlSize(.small)
                    }
                    .disabled(draft.isSending)
                }
            }
            HStack(alignment: .bottom, spacing: 8) {
                TextField(
                    kind == .answer ? String(localized: "Your answer") : String(localized: "Next instruction"),
                    text: Binding(
                        get: { draft.text },
                        set: { draft.edit($0, current: currentTarget) }
                    ),
                    axis: .vertical
                )
                .textFieldStyle(.roundedBorder)
                .lineLimit(1...6)
                .disabled(draft.isSending)
                .onSubmit(send)
                Button(kind == .answer ? String(localized: "Answer") : String(localized: "Send feedback"), action: send)
                    .buttonStyle(.tendPrimary)
                    .disabled(draft.isSending || isStale || draft.target == nil || !draft.hasText)
            }
            if draft.isSending {
                ProgressView().controlSize(.small)
            } else if let failure = draft.failure {
                Label(failure, systemImage: "exclamationmark.circle.fill")
                    .font(TendType.meta)
                    .foregroundStyle(.red)
            } else if draft.sent {
                Label("Sent", systemImage: "checkmark.circle.fill")
                    .font(TendType.meta)
                    .foregroundStyle(.green)
            }
        }
    }

    private func send() {
        guard !isStale else { return }
        submit()
    }
}

private struct FleetStageRow: View {
    let stage: FleetWorkStage
    let isLast: Bool

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            VStack(spacing: 0) {
                Circle()
                    .strokeBorder(stage.state == .waiting ? Color.secondary.opacity(0.4) : stage.state.color, lineWidth: 2)
                    .background(Circle().fill(stage.state == .done ? stage.state.color : Color.clear))
                    .frame(width: 12, height: 12)
                    .padding(.top, 3)
                if !isLast {
                    Rectangle()
                        .fill(Color.secondary.opacity(0.25))
                        .frame(width: 2)
                        .frame(maxHeight: .infinity)
                }
            }
            .frame(width: 12)
            VStack(alignment: .leading, spacing: 1) {
                Text(stage.name).fontWeight(.semibold)
                HStack(spacing: 4) {
                    if let kind = stage.kind {
                        TendAgentLogo(kind: kind, size: 12)
                    }
                    Text(stage.owner)
                }
                .font(TendType.meta)
                .foregroundStyle(.secondary)
            }
            .padding(.bottom, isLast ? 0 : 10)
            Spacer(minLength: 4)
            Text(stage.state.label)
                .font(TendType.meta)
                .foregroundStyle(.secondary)
        }
        .fixedSize(horizontal: false, vertical: true)
    }
}

// MARK: - Hosts and empty board

private struct FleetHostsPopover: View {
    let hosts: [TendFleetHostIdentity]
    let select: (TendFleetHostIdentity) -> Void
    var showLeftovers: () -> Void = {}

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Hosts")
                .font(.headline)
            if hosts.isEmpty {
                Text("No hosts yet.")
                    .foregroundStyle(.secondary)
            }
            ForEach(hosts, id: \.alias) { host in
                Button {
                    select(host)
                } label: {
                    HStack(spacing: 8) {
                        Circle()
                            .fill(fleetHostColor(host.state))
                            .frame(width: 7, height: 7)
                        Text(host.alias).fontWeight(.medium)
                            .lineLimit(1)
                        Spacer(minLength: 12)
                        Text(fleetHostStateLabel(host.state))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
            Divider()
            Button("Leftovers…", action: showLeftovers)
                .buttonStyle(.tendGhost)
                .help("Worktrees tend created on each host, and what keeps them")
        }
        .padding(14)
        .frame(width: 260)
    }
}

struct FleetEmptyBoard: View {
    @ObservedObject var model: AppModel
    let showSessions: Bool
    /// Set while a filter is on: other hosts or projects may have agents.
    var clearFilter: (() -> Void)?
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: TendSpace.xl) {
                if let clearFilter {
                    VStack(alignment: .leading, spacing: TendSpace.s) {
                        Text("Nothing under this filter")
                            .font(TendType.page)
                        Text("Clear the filter to see every host and project.")
                            .font(TendType.body)
                            .foregroundStyle(.secondary)
                        Button("Clear Filters", action: clearFilter)
                            .buttonStyle(.tendPrimary)
                    }
                } else {
                    VStack(alignment: .leading, spacing: TendSpace.s) {
                        Text("Nothing here yet")
                            .font(TendType.page)
                        Text("Run Claude Code or Codex in a terminal session and it appears here by itself. There is nothing to connect. Or start your first agent here:")
                            .font(TendType.body)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                        Button("Start task") { model.presentStartTask() }
                            .buttonStyle(.tendPrimary)
                            .disabled(!model.isConnected || model.isStartingWork)
                    }
                }
                if showSessions { FleetExistingSessions(model: model) }
                HStack(spacing: TendSpace.l) {
                    if showSessions {
                        Button("Take the tour") {
                            openWindow(id: OnboardingPreferences.windowID)
                            NSApp.activate(ignoringOtherApps: true)
                        }
                        .buttonStyle(.link)
                    }
                    MacUsageGuideButton()
                        .buttonStyle(.link)
                }
            }
            .frame(maxWidth: 620, alignment: .leading)
            .padding(32)
            .frame(maxWidth: .infinity, alignment: .top)
        }
    }
}

/// Each host a unit runs on: its icon (the one set for the menu bar) and
/// its name.
struct FleetHostBadges: View {
    let hosts: [TendFleetHostIdentity]

    var body: some View {
        HStack(spacing: 6) {
            ForEach(hosts, id: \.alias) { host in
                let icon = TendHostIcons.icon(for: host.alias, local: host.local)
                HStack(spacing: 3) {
                    TendGlyphFace(value: icon, gradient: TendMenuBarAgentAppearance(identity: host.alias, symbol: icon, provider: "").gradient, size: 14, glyphSize: 7)
                    Text(verbatim: host.alias)
                        .lineLimit(1)
                }
                .help(host.local ? String(localized: "\(host.alias) (this Mac)") : host.alias)
            }
        }
    }
}

/// Lets a card glide from its old lane to its new one: the same id in one
/// namespace across the lanes. Off when the setting is.
///
/// The card glides as one piece (`FleetCardGeometryGroup`). Without it,
/// every text and shape inside every card the move shifts got its own
/// interpolated frame for each frame of the spring, and was laid out and
/// drawn again each time: most of the CPU a move cost.
struct FleetCardMotion: ViewModifier {
    let id: String
    let space: Namespace.ID?

    func body(content: Content) -> some View {
        if let space {
            content
                .modifier(FleetCardGeometryGroup())
                .matchedGeometryEffect(id: id, in: space)
                .transition(.opacity.combined(with: .scale(scale: 0.96)))
        } else {
            content
        }
    }
}

/// `geometryGroup()` where the system has it (macOS 14): the card's
/// position and size animate as one value, and what is inside is placed
/// in that animated frame rather than animating on its own.
struct FleetCardGeometryGroup: ViewModifier {
    func body(content: Content) -> some View {
        if #available(macOS 14.0, *) {
            content.geometryGroup()
        } else {
            content
        }
    }
}

struct FleetLaterMenu: View {
    let deferred: Bool
    let choose: (String?) -> Void

    var body: some View {
        Group {
            if deferred {
                Button("Return now") { choose(nil) }
            } else {
                Menu("Later") {
                    Button("One hour") { choose("hour") }
                    Button("Tomorrow") { choose("tomorrow") }
                    Button("Until it changes") { choose("until_change") }
                }
            }
        }
        .controlSize(.small)
        .frame(maxWidth: .infinity, alignment: .trailing)
    }
}
