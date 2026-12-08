// What a person does with a task once its result is accepted (C2-C):
// Create PR from the task's own branch, and Clean up the agents and the
// worktree tend made for it. Each shows what it will do first (`tend work
// pr|cleanup --dry-run`) and does only that, re-checked when it runs.
import AppKit
import SwiftUI

// MARK: - The row on a task page

@MainActor
final class TaskFinishModel: ObservableObject {
    enum Panel: Equatable {
        case pr(TendTaskFinish.PRPreview)
        case cleanup(TendTaskFinish.CleanupPreview)
    }

    /// The task's newest result was accepted and closed it.
    @Published private(set) var accepted = false
    /// The patch that Accept bound on the owning host (its digest and
    /// result generation), shown on the finish row: Create PR verifies
    /// against it. Nil from an older tendd.
    @Published private(set) var acceptedPatch: TendReviewItem.AcceptedPatch?
    /// The host that said it holds the task's Work record, when the row
    /// had to ask (`TaskFinishRow.candidates`). Writes go only there.
    @Published private(set) var owner: TendFleetHostIdentity?
    /// More than one asked host holds a record for this task, and one has
    /// an accepted result: no host is sure, so nothing is offered.
    @Published private(set) var ambiguousOwners: [String] = []
    @Published private(set) var loading = false
    @Published var panel: Panel?
    @Published var outcome: String?
    @Published var openedURL: URL?
    @Published var failure: String?

    /// What `task_finish` status says on one host: whether it holds the
    /// task's Work record and an accepted result. An older tendd says only
    /// `accepted`, which it can only say about its own record.
    struct OwnerStatus: Decodable, Equatable {
        let accepted: Bool
        var owner: Bool?
        var acceptedPatch: TendReviewItem.AcceptedPatch?

        enum CodingKeys: String, CodingKey {
            case accepted, owner
            case acceptedPatch = "accepted_patch"
        }

        init(accepted: Bool, owner: Bool? = nil, acceptedPatch: TendReviewItem.AcceptedPatch? = nil) {
            self.accepted = accepted
            self.owner = owner
            self.acceptedPatch = acceptedPatch
        }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            accepted = try values.decode(Bool.self, forKey: .accepted)
            owner = try values.decodeIfPresent(Bool.self, forKey: .owner)
            acceptedPatch = try? values.decodeIfPresent(TendReviewItem.AcceptedPatch.self, forKey: .acceptedPatch)
        }

        var holdsRecord: Bool { owner == true || accepted }
        /// Said outright that it holds no record of this task. An older
        /// tendd never says so, and silence never does.
        var deniesRecord: Bool { owner == false && !accepted }
    }

    /// Ask each candidate host whether it holds the task's Work record, and
    /// adopt the one that does. None, or more than one: no owner, so no
    /// write is offered (`ambiguousOwners` names them when one accepted).
    func resolve(_ identity: TendWorkIdentity, candidates: [TendFleetHostIdentity], model: AppModel) async {
        let client = model.client
        let answers = await withTaskGroup(of: (TendFleetHostIdentity, OwnerStatus?).self) { group in
            for candidate in candidates {
                group.addTask {
                    let status: OwnerStatus? = try? await client.taskFinish(
                        "status", identity: identity, host: candidate.local ? nil : candidate.alias
                    )
                    return (candidate, status)
                }
            }
            var answers: [(TendFleetHostIdentity, OwnerStatus?)] = []
            for await answer in group { answers.append(answer) }
            return answers
        }
        guard !Task.isCancelled else { return }
        let decision = Self.owner(answers)
        adopt(owner: decision.owner)
        accepted = decision.accepted
        acceptedPatch = decision.patch
        ambiguousOwners = decision.ambiguous
    }

    /// A preview was made against one owner; when authority moves or is
    /// lost, it and its outcome no longer apply.
    private func adopt(owner next: TendFleetHostIdentity?) {
        if next?.alias != owner?.alias || next == nil {
            panel = nil
            outcome = nil
            openedURL = nil
        }
        owner = next
    }

    /// The owner among the hosts' answers: one host holding the record,
    /// and every other candidate saying outright that it holds none. A
    /// host that did not answer, or an older tendd that cannot say, could
    /// hold one too, so then no host is the owner.
    nonisolated static func owner(
        _ answers: [(TendFleetHostIdentity, OwnerStatus?)]
    ) -> (owner: TendFleetHostIdentity?, accepted: Bool, ambiguous: [String], patch: TendReviewItem.AcceptedPatch?) {
        let holders = answers.compactMap { host, status in status.flatMap { $0.holdsRecord ? (host, $0) : nil } }
        let others = answers.filter { host, _ in !holders.contains { $0.0.alias == host.alias } }
        if holders.count == 1, let only = holders.first, others.allSatisfy({ $0.1?.deniesRecord == true }) {
            return (only.0, only.1.accepted, [], only.1.accepted ? only.1.acceptedPatch : nil)
        }
        let ambiguous = holders.count > 1 && holders.contains { $0.1.accepted }
        return (nil, false, ambiguous ? holders.map(\.0.alias).sorted() : [], nil)
    }

    /// The host `check` last read, so a preview made against another one
    /// is dropped.
    private var checkedHost: String??

    func check(_ identity: TendWorkIdentity, host: String?, model: AppModel) async {
        if let checkedHost, checkedHost != host {
            panel = nil
            outcome = nil
            openedURL = nil
        }
        checkedHost = .some(host)
        if let host {
            guard let status: OwnerStatus = try? await model.client.taskFinish("status", identity: identity, host: host),
                  !Task.isCancelled else { return }
            accepted = status.accepted
            acceptedPatch = status.accepted ? status.acceptedPatch : nil
        } else {
            guard let newest = try? await model.client.newestTaskResult(identity), !Task.isCancelled else { return }
            accepted = newest.disposition?.kind == "accepted" && newest.workClose?.isDone == true
            acceptedPatch = accepted ? newest.disposition?.acceptedPatch : nil
        }
    }

    func preview(_ command: String, _ identity: TendWorkIdentity, host: String?, model: AppModel) async {
        loading = true
        failure = nil
        outcome = nil
        panel = nil
        defer { loading = false }
        do {
            if command == "pr" {
                let preview: TendTaskFinish.PRPreview = try await model.client.taskFinish("pr_preview", identity: identity, host: host)
                panel = .pr(preview)
            } else {
                let preview: TendTaskFinish.CleanupPreview = try await model.client.taskFinish("cleanup_preview", identity: identity, host: host)
                panel = .cleanup(preview)
            }
        } catch {
            failure = error.localizedDescription
        }
    }

    /// "Commit them as <title>": exactly the files the preview listed, on
    /// the task's branch; then Create PR is previewed again.
    func commit(_ offer: TendTaskFinish.CommitOffer, _ identity: TendWorkIdentity, host: String?, model: AppModel) async {
        loading = true
        failure = nil
        do {
            let done: TendTaskFinish.CommitDone = try await model.client.taskFinish("commit", identity: identity, host: host, token: offer.token)
            loading = false
            await preview("pr", identity, host: host, model: model)
            outcome = done.outcome
        } catch let refusal as TendTaskFinish.Failure {
            loading = false
            failure = refusal.localizedDescription
            if refusal.receipt?.state != "pending" { panel = nil }
        } catch {
            loading = false
            let destination = host ?? String(localized: "this Mac")
            failure = String(localized: "Check the task on \(destination) before trying again. Tend could not confirm the outcome.")
            panel = nil
        }
    }

    func confirm(_ identity: TendWorkIdentity, host: String?, model: AppModel) async {
        guard let panel else { return }
        loading = true
        failure = nil
        defer { loading = false }
        do {
            switch panel {
            case .pr(let preview):
                let made: TendTaskFinish.PRCreated = try await model.client.taskFinish("pr", identity: identity, host: host, token: preview.token)
                openedURL = URL(string: made.url)
                outcome = made.created
                    ? String(localized: "Opened a pull request.")
                    : String(localized: "A pull request from this branch is already open.")
            case .cleanup(let preview):
                let done: TendTaskFinish.CleanupDone = try await model.client.taskFinish("cleanup", identity: identity, host: host, token: preview.token)
                var parts = [String]()
                if !done.closed.isEmpty { parts.append(String(localized: "Closed \(done.closed.joined(separator: ", ")).")) }
                if let path = done.removedWorktree { parts.append(String(localized: "Removed \(path).")) }
                if let why = done.worktreeKept { parts.append(String(localized: "Kept the worktree: \(why)")) }
                for skipped in done.skipped where skipped.count == 2 {
                    parts.append(String(localized: "Left \(skipped[0]): \(skipped[1])"))
                }
                outcome = parts.isEmpty ? String(localized: "Nothing to clean up.") : parts.joined(separator: " ")
            }
            self.panel = nil
        } catch let refusal as TendTaskFinish.Failure {
            failure = refusal.localizedDescription
            if refusal.receipt?.state != "pending" { self.panel = nil }
        } catch {
            let destination = host ?? String(localized: "this Mac")
            failure = String(localized: "Check the task on \(destination) before trying again. Tend could not confirm the outcome.")
            self.panel = nil
        }
    }
}

/// A vertical scroll view whose `TaskFinishRow`s can bring what opens
/// under them (a preview, a result, a refusal) into view. The reader has
/// to contain the scroll view, so it is provided here and read by the row.
struct TaskFinishScrollView<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                content.environment(\.taskFinishScroller, proxy)
            }
        }
    }
}

private struct TaskFinishScrollerKey: EnvironmentKey {
    static var defaultValue: ScrollViewProxy? { nil }
}

extension EnvironmentValues {
    var taskFinishScroller: ScrollViewProxy? {
        get { self[TaskFinishScrollerKey.self] }
        set { self[TaskFinishScrollerKey.self] = newValue }
    }
}

/// On a task whose result was accepted: Create PR… and Clean up…, each
/// previewed before it runs on the owning host.
struct TaskFinishRow: View {
    let identity: TendWorkIdentity
    @ObservedObject var model: AppModel
    /// Changes when the task's open results do, so an Accept on its card
    /// is read back here.
    var refresh: String = ""
    /// The host that holds the task's Work record, when the caller knows;
    /// nil with no `candidates` is this Mac.
    var host: TendFleetHostIdentity?
    /// Hosts that may hold the record, when the caller does not know which
    /// (`FleetWork.ownerCandidates`): each is asked, and only a single
    /// holder is written to.
    var candidates: [TendFleetHostIdentity] = []
    @StateObject private var finish = TaskFinishModel()
    /// The scroll view this row sits in, when it offers one
    /// (`TaskFinishScrollView`).
    @Environment(\.taskFinishScroller) private var scroller
    private var resolving: Bool { host == nil && !candidates.isEmpty }
    /// Where finishing runs: the given host, the one that answered, or
    /// this Mac.
    private var owner: TendFleetHostIdentity? { resolving ? finish.owner : host }
    private var remote: String? { owner.flatMap { $0.local ? nil : $0.alias } }
    private var destination: String {
        guard let owner, !owner.local else { return String(localized: "this Mac") }
        return owner.alias
    }
    private var bottomID: String { "task-finish|\(identity.id)" }
    /// Whether a preview, a result or a refusal is open under the buttons.
    private var shownBelow: Bool { finish.panel != nil || finish.outcome != nil || finish.failure != nil }

    var targetID: String { "\(remote ?? "")|\(identity.id)|\(candidates.map(\.alias).joined(separator: ","))" }

    var body: some View {
        // A stack, not a Group: a Group's modifiers go to its children, and
        // until the owner answers there are none, so the `.task` that asks
        // it never ran and Create PR… never showed.
        VStack(alignment: .leading, spacing: 0) {
            if resolving, !finish.ambiguousOwners.isEmpty {
                Label(
                    String(localized: "This task has a record on \(finish.ambiguousOwners.joined(separator: ", ")). Finish it on the host that started it."),
                    systemImage: "questionmark.circle"
                )
                .font(TendType.meta)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            } else if finish.accepted, !resolving || owner != nil {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        Image(systemName: "checkmark.circle.fill")
                            .foregroundStyle(.green)
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Accepted on \(destination). This task is done.")
                                .font(TendType.detail.weight(.medium))
                            // What Create PR verifies against: the patch
                            // Accept bound, by its short digest.
                            if let bound = finish.acceptedPatch?.shortLabel {
                                Text(verbatim: bound)
                                    .font(TendType.meta.monospaced())
                                    .foregroundStyle(.secondary)
                                    .textSelection(.enabled)
                                    .accessibilityIdentifier("tend.taskFinish.boundPatch")
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        if finish.loading { ProgressView().controlSize(.small) }
                        if remote == nil || owner?.mode == "control" {
                            Button("Create PR…") { Task { await finish.preview("pr", identity, host: remote, model: model) } }
                                .buttonStyle(.tendSecondary)
                                .controlSize(.small)
                                .disabled(finish.loading)
                                .help(String(localized: "See where the task's branch would be pushed, then open a pull request"))
                            Button("Clean up…") { Task { await finish.preview("cleanup", identity, host: remote, model: model) } }
                                .buttonStyle(.tendGhost)
                                .controlSize(.small)
                                .disabled(finish.loading)
                                .help(String(localized: "See what would close and what stays, then close the agents tend started and remove the clean worktree"))
                        } else {
                            Text("Ask an operator on \(destination) to finish this task.")
                                .font(TendType.meta)
                                .foregroundStyle(.secondary)
                        }
                    }
                    if remote == nil || owner?.mode == "control", let panel = finish.panel { panelView(panel) }
                    if let outcome = finish.outcome {
                        HStack(spacing: 6) {
                            Text(outcome)
                                .font(TendType.meta)
                                .foregroundStyle(.secondary)
                                .fixedSize(horizontal: false, vertical: true)
                            if let url = finish.openedURL {
                                TaskPullRequestLink(url: url)
                            }
                        }
                    }
                    if let failure = finish.failure {
                        Text(failure)
                            .font(TendType.meta)
                            .foregroundStyle(.red)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .id(bottomID)
            }
        }
        // The preview, the result and a refusal open under the row, often
        // below the panel's fold: bring them (and Commit Them / Create PR)
        // into view instead of leaving the person to scroll for them.
        .onChange(of: shownBelow) { shown in
            guard shown else { return }
            guard let scroller else { return }
            withAnimation(.easeOut(duration: 0.2)) { scroller.scrollTo(bottomID, anchor: .bottom) }
        }
        .task(id: "\(identity.id)|\(host?.alias ?? "")|\(host?.state ?? "")|\(candidates.map { "\($0.alias):\($0.state)" })|\(refresh)") {
            if resolving {
                await finish.resolve(identity, candidates: candidates, model: model)
            } else {
                await finish.check(identity, host: remote, model: model)
            }
        }
    }

    /// What "Commit them" would commit, and what it leaves alone.
    @ViewBuilder
    private func commitOffer(_ offer: TendTaskFinish.CommitOffer) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            if !offer.files.isEmpty {
                Text("Commit them as “\(offer.message)”:")
                    .font(TendType.detail.weight(.medium))
                ForEach(offer.files, id: \.self) { file in
                    Text(verbatim: TendTaskFinish.commitLine(file))
                        .font(TendType.meta.monospaced())
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            ForEach(offer.leftOut, id: \.self) { left in
                Text(verbatim: TendTaskFinish.leftOutLine(left))
                    .font(TendType.meta)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder
    private func panelView(_ panel: TaskFinishModel.Panel) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Runs on \(destination)").font(TendType.meta)
            switch panel {
            case .pr(let preview):
                Text(TendTaskFinish.prLine(preview))
                    .font(TendType.detail)
                    .fixedSize(horizontal: false, vertical: true)
                if preview.uncommitted, preview.enabled {
                    Text("Uncommitted changes are not in the pull request.")
                        .font(TendType.meta)
                        .foregroundStyle(.orange)
                }
                if let offer = preview.commit {
                    commitOffer(offer)
                }
                HStack(spacing: 6) {
                    Spacer(minLength: 0)
                    Button("Cancel") { finish.panel = nil }
                        .buttonStyle(.tendGhost)
                    if let offer = preview.commit, offer.canCommit, preview.existingURL == nil {
                        if preview.enabled {
                            Button("Commit Them") { Task { await finish.commit(offer, identity, host: remote, model: model) } }
                                .buttonStyle(.tendSecondary)
                                .disabled(finish.loading)
                        } else {
                            Button("Commit Them") { Task { await finish.commit(offer, identity, host: remote, model: model) } }
                                .buttonStyle(.tendPrimary)
                                .disabled(finish.loading)
                        }
                    }
                    if let existing = preview.existingURL.flatMap(URL.init(string:)) {
                        Button("Open Pull Request") { NSWorkspace.shared.open(existing) }
                            .buttonStyle(.tendPrimary)
                    } else if preview.enabled {
                        Button("Create PR") { Task { await finish.confirm(identity, host: remote, model: model) } }
                            .buttonStyle(.tendPrimary)
                            .disabled(finish.loading)
                    }
                }
            case .cleanup(let preview):
                ForEach(TendTaskFinish.cleanupLines(preview), id: \.self) { line in
                    Text(line)
                        .font(TendType.detail)
                        .fixedSize(horizontal: false, vertical: true)
                }
                HStack(spacing: 6) {
                    Spacer(minLength: 0)
                    Button("Cancel") { finish.panel = nil }
                        .buttonStyle(.tendGhost)
                    if !preview.nothing {
                        Button("Clean up") { Task { await finish.confirm(identity, host: remote, model: model) } }
                            .buttonStyle(.tendPrimary)
                            .disabled(finish.loading)
                    }
                }
            }
        }
        .padding(8)
        .background(.background.opacity(0.6), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
    }
}
