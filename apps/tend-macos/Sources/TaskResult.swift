// A task's result next to its conversation (APPROACHABLE P3): what changed
// in its checkout, the pull requests its agents recorded, and the results
// and questions waiting on the person, all on the task's own page.
import AppKit
import SwiftUI

// MARK: - Rules

enum TaskResult {
    /// The result that just arrived, to bring into view: the first id not
    /// on screen before; nil when none arrived (one went away, or none).
    static func newResult(before: [String], after: [String]) -> String? {
        let shown = Set(before)
        return after.first { !shown.contains($0) }
    }

    /// The decisions that belong to a task. One that names a Work belongs
    /// to that Work alone, and only when nothing about it is ambiguous: the
    /// same workspace and id, on one of the task's hosts (this Mac for a
    /// Work with no agents left). One that names the id without its
    /// workspace also needs its asker to be one of the task's agents, as
    /// does one that names no Work. Questions nobody can answer stay in
    /// Your turn's folded group.
    static func decisions(
        in decisions: [FleetDecision],
        agentIDs: Set<String>,
        work: TendWorkIdentity?,
        hostAliases: Set<String>
    ) -> [FleetDecision] {
        decisions.filter { decision in
            guard !decision.isUnanswerable else { return false }
            let askedByMine = decision.askerAgentID.map(agentIDs.contains) ?? false
            guard let recorded = decision.workID, !recorded.isEmpty else { return askedByMine }
            guard let work, recorded == work.workID else { return false }
            let onMyHost = hostAliases.isEmpty ? decision.host.local : hostAliases.contains(decision.host.alias)
            guard onMyHost else { return false }
            guard let workspace = decision.workspaceID, !workspace.isEmpty else { return askedByMine }
            return workspace == work.workspaceID
        }
    }

    static func decisions(for work: FleetWork, in decisions: [FleetDecision]) -> [FleetDecision] {
        let identity: TendWorkIdentity? = if case .work(let identity) = work.source { identity } else { nil }
        return self.decisions(
            in: decisions,
            agentIDs: Set((work.agents + work.helpers).map(\.id)),
            work: identity,
            hostAliases: Set(work.hostAliases)
        )
    }

    /// The web pull requests these decisions point at, each once, in the
    /// order they were recorded.
    /// `recorded`: the evidence of every review filed for the task, decided
    /// or not, so a pull request stays once its result is accepted.
    static func pullRequests(in decisions: [FleetDecision], recorded: [TendEvidence] = []) -> [URL] {
        var seen = Set<String>()
        var urls: [URL] = []
        for case .pullRequest(let raw) in decisions.flatMap(\.evidence) + recorded {
            guard let url = URL(string: raw.trimmingCharacters(in: .whitespaces)),
                  ["https", "http"].contains(url.scheme?.lowercased() ?? ""),
                  seen.insert(url.absoluteString.lowercased()).inserted else { continue }
            urls.append(url)
        }
        return urls
    }

    /// The local tasks a page can read a record for: a Work on this Mac.
    static func localWork(_ work: FleetWork) -> TendWorkIdentity? {
        guard case .work(let identity) = work.source, work.agents.contains(where: \.host.local) || work.agents.isEmpty else { return nil }
        return identity
    }

    /// The checkout a task's changes are read from: its focus agent's (the
    /// one that needs the person or does the current stage), else its
    /// first agent's.
    static func changesSource(for work: FleetWork) -> ChangesSource? {
        guard let hosted = work.focus ?? work.agents.first else { return nil }
        return changesSource(for: hosted)
    }

    static func changesSource(for hosted: TendHostedAgent) -> ChangesSource {
        let panePath = hosted.pane?.currentPath ?? ""
        return ChangesSource(
            hostAlias: hosted.host.alias,
            isLocal: hosted.host.local,
            path: panePath.isEmpty ? hosted.agent.cwd : panePath
        )
    }

    /// Any agent of the task still at it: the summary reads again once
    /// they have all settled.
    static func activity(_ agents: [TendHostedAgent]) -> String {
        agents.contains { TendAttention.activeStates.contains($0.agent.state) } ? "working" : "idle"
    }
}

// MARK: - Changes summary

/// One line on what a task changed: its branch, and the files and lines
/// since the branch base (committed or not), else the uncommitted ones.
struct TaskChangesSummary: Equatable, Sendable {
    var root: String
    var branch: String
    /// What the counts compare with, e.g. `origin/main`; nil when only the
    /// uncommitted changes could be read.
    var base: String?
    /// The counts start at the commit the task started from (the Task
    /// contract's `checkout.base_commit`), not at a branch base.
    var sinceTaskStart = false
    var files: Int
    var added: Int
    var deleted: Int
    /// The checkout is on this branch now, not the one the task started
    /// on.
    var movedTo: String? = nil

    var repositoryName: String { (root as NSString).lastPathComponent }
}

@MainActor
final class TaskChangesSummaryModel: ObservableObject {
    enum Phase: Equatable {
        case idle
        case loading
        case loaded(TaskChangesSummary)
        case unavailable(ChangesFailure)
    }

    @Published private(set) var phase: Phase = .idle
    private var source: ChangesSource?
    private var start: TaskStart?
    private var task: Task<Void, Never>?

    func load(_ source: ChangesSource?, start: TaskStart? = nil) {
        guard let source else {
            task?.cancel()
            self.source = nil
            phase = .unavailable(.noPath)
            return
        }
        if source == self.source, start == self.start, phase != .idle { return }
        self.source = source
        self.start = start
        reload()
    }

    func reload() {
        guard let source else { return }
        let start = start
        task?.cancel()
        if case .loaded = phase {} else { phase = .loading }
        task = Task { [weak self] in
            let next = await Self.read(source, start: start)
            guard !Task.isCancelled, let self, self.source == source, self.start == start else { return }
            self.phase = next
        }
    }

    /// Reads off the main actor with the Changes module's bounded git.
    /// With the task's `start_snapshot` (the Task contract), the counts are
    /// the whole tree now against the tree at start, tracked and untracked;
    /// otherwise since the branch base, else the uncommitted changes alone.
    nonisolated static func read(_ source: ChangesSource, start: TaskStart? = nil) async -> Phase {
        guard source.isLocal else { return .unavailable(.remote(source.hostAlias)) }
        // A recorded start names the checkout; a pane's directory can wander.
        guard let path = start?.path ?? source.path, !path.isEmpty else { return .unavailable(.noPath) }
        guard FileManager.default.fileExists(atPath: path) else {
            return .unavailable(start == nil ? .noPath : .error(String(localized: "This folder no longer exists")))
        }
        guard let git = await Task.detached(operation: { GitRunner.shared }).value else {
            return .unavailable(.gitMissing)
        }
        let loader = ChangesLoader(git: git)
        let root: String
        switch await loader.repositoryRoot(for: path) {
        case .success(let value): root = value
        case .failure(let failure): return .unavailable(failure)
        }
        let status: GitStatusSnapshot
        switch await loader.status(root: root) {
        case .success(let value): status = value
        case .failure(let failure): return .unavailable(failure)
        }
        let branch = status.branch.displayName
        let movedTo: String? = if let expected = start?.branch, status.branch.head != expected { branch } else { nil }
        if let start {
            // Never another comparison in its place: a count under the
            // task-start label must be one.
            guard let counts = await snapshotCounts(since: start.snapshot, root: root, git: git) else {
                return .unavailable(.error(String(localized: "Couldn't compare this checkout with the task's start")))
            }
            return .loaded(TaskChangesSummary(
                root: root, branch: branch, base: String(start.snapshot.prefix(8)), sinceTaskStart: true,
                files: counts.count, added: counts.reduce(0) { $0 + ($1.added ?? 0) },
                deleted: counts.reduce(0) { $0 + ($1.deleted ?? 0) }, movedTo: movedTo
            ))
        }
        let untracked = await loader.uncommittedCounts(root: root, files: status.files.filter { $0.group == .untracked })
        var files: [ChangedFile]
        var baseRef: String?
        if let base = await loader.branchBase(root: root, upstream: status.branch.upstream),
           case .success(let branchFiles) = await loader.branchFiles(root: root, base: base) {
            files = branchFiles + untracked
            baseRef = base.ref
        } else {
            files = await loader.uncommittedCounts(root: root, files: status.files)
        }
        // A file staged and changed again counts once.
        var byPath: [String: (added: Int, deleted: Int)] = [:]
        for file in files {
            let old = byPath[file.path] ?? (0, 0)
            byPath[file.path] = (old.added + (file.added ?? 0), old.deleted + (file.deleted ?? 0))
        }
        return .loaded(TaskChangesSummary(
            root: root,
            branch: branch,
            base: baseRef,
            files: byPath.count + status.omittedCount,
            added: byPath.values.reduce(0) { $0 + $1.added },
            deleted: byPath.values.reduce(0) { $0 + $1.deleted },
            movedTo: movedTo
        ))
    }

    /// The whole tree now against the start snapshot, staged as tend
    /// staged it at start (`TaskTreeSession`). Nil when the snapshot is not
    /// a commit here, git fails, or the answer was cut.
    nonisolated static func snapshotCounts(since snapshot: String, root: String, git: GitRunner) async -> [LineCounts]? {
        guard let session = await TaskTreeSession.prepare(root: root, snapshot: snapshot, git: git) else { return nil }
        return await session.counts(git: git)
    }
}

/// A task's Work record on this Mac: its checkout and the evidence of every
/// review filed for it. Read when the page opens, when its agents settle and
/// when its decisions change.
@MainActor
final class TaskRecordModel: ObservableObject {
    /// What the page may count from: nothing until the record is read, then
    /// the recorded start, none (older Work), or a start that cannot be used.
    enum Start: Equatable {
        case pending
        case none
        case start(TaskStart)
        case unreadable(String)
    }

    @Published private(set) var start: Start = .pending
    @Published private(set) var checkout: TendTaskCheckout?
    @Published private(set) var evidence: [TendEvidence] = []
    /// Pull requests on screen when a read began, kept until it lands: an
    /// accepted result leaves the queue before its record is read again.
    @Published private(set) var held: [TendEvidence] = []
    private var identity: TendWorkIdentity?
    private var token: UUID?

    func load(_ identity: TendWorkIdentity?, client: TendIPCClient, again: Bool = false, holding: [TendEvidence] = []) {
        guard identity != self.identity || again else { return }
        if identity != self.identity {
            start = identity == nil ? .none : .pending
            checkout = nil
            evidence = []
            held = []
        }
        self.identity = identity
        guard let identity else {
            token = nil
            return
        }
        held = Array(Set(held + holding.filter { if case .pullRequest = $0 { true } else { false } }))
        let token = UUID()
        self.token = token
        Task {
            let next: Start
            var reviews: [TendReviewItem]?
            var observedCheckout: TendTaskCheckout?
            do {
                if let read = try await client.workRecordShow(identity) {
                    let checkout = read.record?.plan?.checkout
                    observedCheckout = checkout
                    if read.record?.plan?.checkoutUnreadable == true {
                        next = .unreadable(String(localized: "This task's start record can't be used"))
                    } else if let checkout, checkout.startSnapshot != nil {
                        next = checkout.start.map(Start.start) ?? .unreadable(String(localized: "This task's start record can't be used"))
                    } else {
                        next = .none
                    }
                    reviews = read.reviews
                } else {
                    next = .none
                }
            } catch {
                // An observed Work has no record: that is no start, not a
                // failure.
                let message = error.localizedDescription
                next = message.contains("no Work record") ? .none : .unreadable(String(localized: "Couldn't read this task's record: \(message)"))
            }
            guard self.token == token else { return }
            if start != next { start = next }
            if checkout != observedCheckout { checkout = observedCheckout }
            // Only a read with its review list replaces what is known, and
            // only then do the links held across it go.
            if let reviews {
                let fresh = reviews.flatMap(\.allEvidence)
                if evidence != fresh { evidence = fresh }
                held = []
            }
        }
    }
}

/// The execution details for each window that participates in the task.
private struct TaskRunSection: View {
    let group: TendWorkGroup
    let localHost: String
    let checkout: TendTaskCheckout?

    private struct Window: Hashable {
        let host: String
        let local: Bool
        var socket: String? = nil
        var session: String? = nil
        var window: String? = nil
    }

    var body: some View {
        let live = Dictionary(grouping: group.participants) { agent in
            Window(host: agent.host.alias, local: agent.host.local, socket: agent.pane?.endpointSocket,
                   session: agent.pane?.stableSessionID, window: agent.pane?.stableWindowID)
        }
        let matching = live.keys.filter { key in
            key.local && key.window != nil && key.window == group.pipelineRun?.windowID
        }
        let durable = group.pipelineRun.map { run in
            matching.count == 1 ? matching[0] : Window(host: localHost, local: true, window: run.windowID)
        }
        let windows = Set(live.keys).union(durable.map { [$0] } ?? []).sorted {
            ($0.host, $0.socket ?? "", $0.session ?? "", $0.window ?? "")
                < ($1.host, $1.socket ?? "", $1.session ?? "", $1.window ?? "")
        }
        ForEach(windows, id: \.self) { window in
            let run = window == durable ? group.pipelineRun : nil
            let agents = live[window] ?? []
            let terminals = Set(agents.compactMap { agent -> String? in
                guard let pane = agent.pane, !pane.session.isEmpty,
                      !pane.windowIndex.isEmpty, !pane.paneIndex.isEmpty else { return nil }
                return "\(pane.session):\(pane.windowIndex).\(pane.paneIndex)"
            }).sorted()
            let path = ([run?.cwd] + agents.map { $0.pane?.currentPath ?? $0.agent.cwd })
                .compactMap { $0 }.first { !$0.isEmpty }
            let branch = window.local && path == checkout?.path ? checkout?.branch : nil
            TaskSection(title: run.map { LocalizedStringKey("Run · \($0.generation)") } ?? "Run") {
                VStack(alignment: .leading, spacing: 6) {
                    detail("Host", window.host)
                    if let path { detail("Checkout", path) }
                    if let branch { detail("Branch", branch) }
                    if !terminals.isEmpty { detail("Terminal", terminals.joined(separator: ", ")) }
                }
                .font(TendType.meta)
            }
        }
    }

    private func detail(_ label: LocalizedStringKey, _ value: String) -> some View {
        LabeledContent {
            Text(verbatim: value).textSelection(.enabled)
        } label: {
            Text(label)
        }
    }
}

/// Where a task started (`WorkPlan.checkout` in the Task contract).
struct TaskStart: Equatable, Sendable {
    /// `start_snapshot`: a commit of the whole tree at start.
    var snapshot: String
    /// `path`: the directory the agent runs in.
    var path: String?
    /// The branch checked out at start; nil when detached.
    var branch: String?
}

// MARK: - Views

/// The task page's Result: what changed in the checkout with Review changes,
/// the pull requests its agents recorded, and the results waiting to be
/// accepted. Questions for the person come first, under Your turn.
struct TaskResultSection: View {
    let source: ChangesSource?
    /// The task's Work on this Mac, whose record says where it started and
    /// which results its agents reported, decided or not.
    var work: TendWorkIdentity? = nil
    /// "working" while any agent of the task is; the summary reads again
    /// once they settle.
    let activity: String
    let decisions: [FleetDecision]
    let card: (FleetDecision) -> FleetDecisionCard
    /// Opens the full Changes module; nil where none can open.
    /// Opens the full Changes module, from the task's start when it has
    /// one; nil where none can open.
    let viewChanges: ((TaskStart?) -> Void)?
    /// Reads each reported result's changes on its host; nil shows none.
    var model: AppModel? = nil
    var runGroup: TendWorkGroup? = nil
    /// Create PR and Clean up once the task's result is accepted (C2-C),
    /// given the task's open results as a refresh key.
    var finish: ((String) -> TaskFinishRow)? = nil
    @StateObject private var summary = TaskChangesSummaryModel()
    @StateObject private var record = TaskRecordModel()
    /// The panel's scroll view, when it offers one (`TaskFinishScrollView`).
    @Environment(\.taskFinishScroller) private var scroller

    private var start: TaskStart? {
        if case .start(let start) = record.start { return start }
        return nil
    }

    /// Where the summary reads: the recorded checkout, on this Mac, when the
    /// task has one; otherwise its agent's.
    private var readSource: ChangesSource? {
        if let path = start?.path { return ChangesSource(hostAlias: source?.hostAlias ?? "local", isLocal: true, path: path) }
        return source
    }

    /// Until the record is read the page counts nothing; a start that cannot
    /// be used is said, never replaced by another comparison.
    private func loadSummary() {
        switch record.start {
        case .pending where work != nil: return
        case .unreadable: return
        default: summary.load(readSource, start: start)
        }
    }

    private var questions: [FleetDecision] { decisions.filter(\.isHumanRequest) }
    private var results: [FleetDecision] { decisions.filter { !$0.isHumanRequest } }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            if let runGroup, let model {
                TaskRunSection(group: runGroup, localHost: model.localHostAlias, checkout: record.checkout)
            }
            if !questions.isEmpty {
                TaskSection(title: "Your turn") {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(questions) { card($0) }
                    }
                }
            }
            TaskSection(title: "Result") {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(results) { decision in
                        card(decision)
                            .id("task-result|\(decision.id)")
                    }
                    if let finish {
                        let row = finish(results.map(\.id).joined(separator: ","))
                        row.id(row.targetID)
                    }
                    if !changesAreMoot { changesRow }
                    let pulls = TaskResult.pullRequests(in: decisions, recorded: record.evidence + record.held)
                    if !pulls.isEmpty {
                        PipelineFlowLayout(spacing: 6) {
                            ForEach(pulls, id: \.self) { TaskPullRequestLink(url: $0) }
                        }
                    }
                }
            }
        }
        .onAppear {
            if let model { record.load(work, client: model.client) }
            if work == nil || model == nil { summary.load(source, start: nil) } else { loadSummary() }
        }
        .onChange(of: source) { _ in loadSummary() }
        .onChange(of: record.start) { _ in loadSummary() }
        .onChange(of: work) { next in if let model { record.load(next, client: model.client) } }
        // A result filed, accepted or returned: read the record again, and
        // keep the links on screen until it lands.
        .onChange(of: decisions.map(\.id)) { [decisions] _ in
            // `decisions` here is what was on screen before the change: an
            // accepted result's link is held from it.
            if let model { record.load(work, client: model.client, again: true, holding: decisions.flatMap(\.evidence)) }
        }
        // A result filed while the panel is open (as when a dialog handoff
        // brings the person back before the agent finishes, C9-B) comes
        // into view with its Accept, instead of below the panel's fold.
        .onChange(of: results.map(\.id)) { [results] next in
            guard let scroller, let new = TaskResult.newResult(before: results.map(\.id), after: next) else { return }
            // Without an animation: an animated scroll left the panel's
            // accessibility a step behind what it drew.
            scroller.scrollTo("task-result|\(new)", anchor: .center)
        }
        .onChange(of: activity) { [activity] next in
            guard ChangesRefreshRules.settled(from: activity, to: next) else { return }
            summary.reload()
            if let model { record.load(work, client: model.client, again: true) }
        }
    }

    @ViewBuilder
    /// A reported result says itself whether code came with it; "its folder
    /// is not a git repository" under it answers nothing.
    private var changesAreMoot: Bool {
        if case .unreadable = record.start { return false }
        guard !results.isEmpty, case .unavailable(let failure) = summary.phase else { return false }
        switch failure {
        case .noPath, .notRepository: return true
        case .remote, .gitMissing, .error: return false
        }
    }

    private var changesRow: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: "arrow.triangle.branch")
                .foregroundStyle(.secondary)
            summaryText
                .frame(maxWidth: .infinity, alignment: .leading)
            if let viewChanges, canView {
                Button("Review changes") { viewChanges(start) }
                    .buttonStyle(.tendSecondary)
                    .controlSize(.small)
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    /// Only while the summary on screen is the one the record allows: never
    /// a branch comparison under a start that is loading or unreadable.
    private var canView: Bool {
        switch record.start {
        case .unreadable: return false
        case .pending where work != nil: return false
        default: break
        }
        if case .loaded = summary.phase { return true }
        return false
    }

    @ViewBuilder
    private var summaryText: some View {
        if case .unreadable(let message) = record.start {
            Text(message)
                .font(TendType.meta)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        } else {
            summaryPhaseText
        }
    }

    @ViewBuilder
    private var summaryPhaseText: some View {
        switch summary.phase {
        case .idle, .loading:
            Text("Reading git status…")
                .font(TendType.meta)
                .foregroundStyle(.secondary)
        case .loaded(let value):
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(verbatim: value.branch)
                        .font(TendType.detail.weight(.medium))
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .help(value.root)
                    if value.files > 0 {
                        Text("\(value.files) files")
                            .font(TendType.detail)
                            .foregroundStyle(.secondary)
                        ChangeCountsLabel(added: value.added, deleted: value.deleted)
                    }
                }
                Text(caption(value))
                    .font(TendType.meta)
                    .foregroundStyle(.secondary)
                if let other = value.movedTo {
                    Text("The checkout is on \(other) now")
                        .font(TendType.meta)
                        .foregroundStyle(.orange)
                }
            }
        case .unavailable(let failure):
            Text(reason(failure))
                .font(TendType.meta)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func caption(_ value: TaskChangesSummary) -> String {
        if value.sinceTaskStart {
            return value.files > 0
                ? String(localized: "Changes in this checkout since the task started")
                : String(localized: "No changes since the task started")
        }
        return switch (value.files > 0, value.base) {
        case (true, let base?): String(localized: "Changed since \(base), committed or not")
        case (true, nil): String(localized: "Uncommitted changes")
        case (false, let base?): String(localized: "No changes since \(base)")
        case (false, nil): String(localized: "No uncommitted changes")
        }
    }

    private func reason(_ failure: ChangesFailure) -> String {
        switch failure {
        case .noPath: String(localized: "No working directory recorded for this task")
        case .remote(let alias): String(localized: "Runs on \(alias); changes are read from this Mac's checkouts")
        case .gitMissing: String(localized: "git was not found")
        case .notRepository(let path): String(localized: "\((path as NSString).abbreviatingWithTildeInPath) is not a git repository")
        case .error(let message): message
        }
    }
}

/// A pull request one of the task's agents recorded, opened in the browser.
struct TaskPullRequestLink: View {
    let url: URL

    var body: some View {
        Button { NSWorkspace.shared.open(url) } label: {
            Label(TendEvidence.pullRequestLabel(url.absoluteString), systemImage: "arrow.triangle.pull")
                .font(TendType.label)
                .lineLimit(1)
        }
        .buttonStyle(.tendSecondary)
        .controlSize(.small)
        .help(url.absoluteString)
    }
}

/// A titled block on a task page, like the inspector's other sections.
struct TaskSection<Content: View>: View {
    let title: LocalizedStringKey
    @ViewBuilder var content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title)
                .font(TendType.label.weight(.semibold))
                .foregroundStyle(.secondary)
                .textCase(.uppercase)
            content
        }
    }
}

/// The full Changes module over Home, for a task's checkout: the diff, line
/// comments, and a review sent back to the agent, without leaving the task.
struct TaskChangesSheet: View {
    /// nil once the task's Work and pane are both gone.
    let target: ReviewTarget?
    @ObservedObject var model: AppModel
    /// Where the task started: Changes reads its checkout, Since Start first.
    var taskStart: TaskStart? = nil
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("Changes")
                    .font(TendType.cardTitle)
                Spacer()
                Button("Done") { dismiss() }
                    .buttonStyle(.tendSecondary)
                    .keyboardShortcut(.cancelAction)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            Divider()
            switch target {
            case .pane(let pane): ChangesWorkspaceView(pane: pane, model: model, taskStart: taskStart)
            case .work(let work): ChangesWorkspaceView(work: work, model: model, taskStart: taskStart)
            case nil:
                ChangesEmptyState(
                    title: "No working directory",
                    systemImage: "folder.badge.questionmark",
                    message: Text("This task has no running agent to read changes from.")
                ) { EmptyView() }
            }
        }
        .frame(minWidth: 860, idealWidth: 1040, minHeight: 560, idealHeight: 720)
    }
}

extension FleetDecisionFeed {
    /// A decision card wired to this feed, as Home and a task page show it.
    func card(
        _ decision: FleetDecision,
        model: AppModel,
        openRevision: @escaping (FleetRevisionTarget) -> Void,
        openAsker: (() -> Void)?,
        autoLoadChanges: Bool = false,
        accepted: (() -> Void)? = nil
    ) -> FleetDecisionCard {
        FleetDecisionCard(
            decision: decision,
            busy: busy.contains(decision.id),
            failure: failures[decision.id],
            openRevision: openRevision,
            answer: { [self] text in await answer(decision, text: text, model: model) },
            decide: { [self] choice in
                let decided = await decide(decision, choice, model: model)
                if decided, choice.disposition == .accepted || choice.disposition == .acceptIncomplete { accepted?() }
                return decided
            },
            asker: decision.isHumanRequest || decision.decidedElsewhere ? nil : model.decisionAsker(decision),
            openAsker: openAsker,
            decline: decision.isHumanRequest ? { [self] reason in await decline(decision, reason: reason, model: model) } : nil,
            dashboard: dashboard,
            draft: drafts.row(for: decision.id),
            evidenceModel: model,
            autoLoadChanges: autoLoadChanges
        )
    }
}
