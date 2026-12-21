// What the person already decided, newest first, from tendd's record
// (`decision_history`): review dispositions, Home's Mark reviewed, Send feedback
// and answers, and answered human requests.
import SwiftUI

/// One decided item as the history lists it.
struct FleetDecidedRow: Identifiable, Hashable, Sendable {
    enum Verdict: Hashable, Sendable {
        case looksGood, sentBack, answered, accepted, returned, withdrawn
        /// A human request's reply status other than `completed`.
        case replied(String)
        /// The person closed a question whose asker was gone.
        case closedAskerGone
        /// tend closed one of its own items.
        case closedByTend
        /// The person saw an FYI (`collaboration_fyi_v1`): no answer given.
        case seen
    }

    let id: String
    let verdict: Verdict
    /// What was decided: the question, or the result's summary.
    let title: String
    /// What the person said: the answer, or the note.
    let said: String?
    /// Who asked, or what it was about.
    let context: String?
    let at: Date?
    /// The owner's paired device made this decision, as its host verified
    /// (`verified_by`).
    var verifiedBy: TendVerifiedSender?

    init(_ item: TendDecidedItem) {
        switch item {
        case .review(let review):
            id = "review:\(review.id)"
            let disposition = review.disposition
            switch (review.homeAction, disposition?.kind) {
            case (.looksGood?, _): verdict = .looksGood
            case (.sentBack?, _): verdict = .sentBack
            case (.answered?, _): verdict = .answered
            case (nil, "returned"): verdict = .returned
            case (nil, "withdrawn"): verdict = .withdrawn
            default: verdict = .accepted
            }
            title = review.decision?.needed ?? review.summary
            said = disposition?.note
            context = review.homeAction == nil
                ? review.askedBy + " · " + review.target.text
                : review.target.text
            at = (disposition?.at).flatMap(TendUsageTimestamp.parse)
        case .humanAnswer(let answer):
            id = "human:\(answer.request.requestID)"
            var verdict: Verdict = answer.status == "completed" ? .answered : .replied(answer.status)
            title = answer.request.decision?.needed ?? answer.request.body
            // A close says why instead of the reply the asker got.
            if let closure = answer.closure {
                verdict = .closedAskerGone
                said = closure.text
            } else if answer.seen != nil {
                // Seen answered it with tendd's words, not the person's.
                verdict = .seen
                said = nil
            } else {
                said = answer.answer
            }
            self.verdict = verdict
            context = answer.request.fromAlias.map { "@\($0)" } ?? answer.request.fromPane
            at = TendUsageTimestamp.parse(answer.answeredAt)
            verifiedBy = answer.verifiedBy
        case .closedByTend(let closed):
            id = "closed:\(closed.request.requestID)"
            verdict = .closedByTend
            title = closed.request.decision?.needed ?? closed.request.body
            said = closed.reasonDescription
            context = closed.request.fromAlias.map { "@\($0)" } ?? String(localized: "tend")
            at = TendUsageTimestamp.parse(closed.closedAt)
        }
    }

    var label: String {
        switch verdict {
        case .looksGood: String(localized: "Reviewed")
        case .sentBack: String(localized: "Feedback sent")
        case .answered: String(localized: "Answered")
        case .accepted: String(localized: "Accepted")
        case .returned: String(localized: "Returned")
        case .withdrawn: String(localized: "Withdrawn")
        case .replied(let status): collaborationStatusLabel(status)
        case .closedAskerGone: String(localized: "Closed")
        case .closedByTend: String(localized: "Closed by tend")
        case .seen: String(localized: "Seen")
        }
    }

    var systemImage: String {
        switch verdict {
        case .looksGood, .accepted: "checkmark.circle.fill"
        case .sentBack, .returned: "arrow.uturn.backward.circle.fill"
        case .answered: "text.bubble.fill"
        case .withdrawn: "minus.circle.fill"
        case .replied, .closedAskerGone: "xmark.circle.fill"
        case .closedByTend: "gearshape.circle.fill"
        case .seen: "eye.circle.fill"
        }
    }

    var tint: Color {
        switch verdict {
        case .looksGood, .accepted: .green
        case .sentBack, .returned: .orange
        case .answered: .blue
        case .withdrawn, .replied, .closedAskerGone, .closedByTend, .seen: .secondary
        }
    }
}

private struct RemoteFinishedTask: Identifiable, Sendable {
    let host: TendFleetHostIdentity
    let identity: TendWorkIdentity
    let row: FleetDecidedRow

    var id: String { "\(host.alias)/\(identity.id)" }

    init?(host: TendFleetHostIdentity, item: TendDecidedItem) {
        guard case .review(let review) = item,
              review.disposition?.kind == "accepted", review.workClose?.isDone == true,
              review.target.kind == "work",
              let workspace = review.target.workspace, let work = review.target.work else { return nil }
        self.host = host
        identity = TendWorkIdentity(workspaceID: workspace, workID: work)
        row = FleetDecidedRow(item)
    }
}

struct FleetDecisionHistoryView: View {
    @ObservedObject var feed: FleetDecisionFeed
    @ObservedObject var model: AppModel
    let reload: () async -> Void
    @State private var filter = ""
    @State private var finished: [RemoteFinishedTask] = []

    private var remoteHosts: [TendFleetHostIdentity] {
        model.executionSnapshot.hosts.filter {
            !$0.local && $0.capabilities?.contains("task_finish_v1") == true
                && $0.capabilities?.contains("fleet_decision_history_v1") == true
        }.map(\.identity)
    }

    private func loadRemoteTasks() async {
        let client = model.client
        let hosts = remoteHosts
        let fresh = await withTaskGroup(of: [RemoteFinishedTask].self) { group in
            for host in hosts where ["online", "degraded"].contains(host.state) {
                group.addTask {
                    guard let history = try? await client.remoteTaskHistory(host: host) else { return [] }
                    var seen = Set<String>()
                    return history.items.compactMap { item in
                        let task = RemoteFinishedTask(host: host, item: item)
                        return task.flatMap { seen.insert($0.id).inserted ? $0 : nil }
                    }
                }
            }
            var result = [RemoteFinishedTask]()
            for await tasks in group { result.append(contentsOf: tasks) }
            return result.sorted { ($0.row.at ?? .distantPast) > ($1.row.at ?? .distantPast) }
        }
        if !Task.isCancelled { finished = fresh }
    }

    private var filteredTasks: [RemoteFinishedTask] {
        let query = filter.trimmingCharacters(in: .whitespaces)
        guard !query.isEmpty else { return finished }
        return finished.filter {
            [$0.host.alias, $0.row.title, $0.row.context ?? ""].contains { $0.localizedCaseInsensitiveContains(query) }
        }
    }

    private var rows: [FleetDecidedRow] {
        let rows = (feed.history?.items ?? []).map(FleetDecidedRow.init)
        let query = filter.trimmingCharacters(in: .whitespaces)
        guard !query.isEmpty else { return rows }
        return rows.filter { row in
            [row.title, row.said, row.context, row.label].compactMap { $0 }
                .contains { $0.localizedCaseInsensitiveContains(query) }
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                if feed.history != nil {
                    TextField("Filter", text: $filter)
                        .textFieldStyle(.roundedBorder)
                        .frame(maxWidth: 260)
                }
                if let history = feed.history, history.truncated {
                    Text("Showing the latest \(history.items.count)")
                        .font(TendType.meta)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                if feed.historyLoading {
                    ProgressView().controlSize(.small)
                }
                Button {
                    Task {
                        await reload()
                        await loadRemoteTasks()
                    }
                } label: {
                    Image(systemName: "arrow.clockwise")
                }
                .buttonStyle(.tendGhost)
                .disabled(feed.historyLoading)
                .help("Check again")
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 10)
            if let error = feed.historyError {
                Label(error, systemImage: "exclamationmark.triangle")
                    .font(TendType.meta)
                    .foregroundStyle(.orange)
                    .padding(.horizontal, 20)
                    .padding(.bottom, 6)
            }
            if let history = feed.history {
                if !history.unavailable.isEmpty {
                    Label(String(localized: "Some decisions could not be read: \(history.unavailable.joined(separator: "; "))"),
                          systemImage: "exclamationmark.circle")
                        .font(TendType.meta)
                        .foregroundStyle(.orange)
                        .padding(.horizontal, 20)
                }
                let rows = rows
                if rows.isEmpty && filteredTasks.isEmpty {
                    empty(history.items.isEmpty ? String(localized: "Nothing decided yet.") : String(localized: "No matching decisions."))
                } else {
                    TaskFinishScrollView {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            ForEach(filteredTasks) { task in
                                VStack(alignment: .leading, spacing: 0) {
                                    FleetDecidedRowView(row: task.row)
                                    TaskFinishRow(identity: task.identity, model: model, refresh: task.row.id, host: task.host)
                                        .padding(.horizontal, 20)
                                        .padding(.bottom, 8)
                                }
                                Divider().padding(.leading, 46)
                            }
                            ForEach(rows) { row in
                                FleetDecidedRowView(row: row)
                                Divider().padding(.leading, 46)
                            }
                        }
                        .padding(.vertical, 4)
                    }
                }
            } else if feed.historyUnsupported {
                empty(String(localized: "This tendd keeps no decision history. Update tend to record decisions."))
            } else if feed.historyError != nil {
                empty(String(localized: "The history could not be read. Check again."))
            } else {
                empty(String(localized: "Reading the history…"))
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .task { await reload() }
        .task(id: remoteHosts) { await loadRemoteTasks() }
    }

    private func empty(_ text: String) -> some View {
        VStack(spacing: 8) {
            Image(systemName: "clock.arrow.circlepath")
                .font(TendType.emptyIcon)
                .foregroundStyle(.secondary)
            Text(verbatim: text)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
        }
        .padding(32)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

struct FleetDecidedRowView: View {
    let row: FleetDecidedRow

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: row.systemImage)
                .font(TendType.icon)
                .foregroundStyle(row.tint)
                .frame(width: 20)
            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(verbatim: row.label)
                        .font(TendType.meta.weight(.semibold))
                        .foregroundStyle(row.tint)
                    if let context = row.context, !context.isEmpty {
                        Text(verbatim: context)
                            .font(TendType.meta)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                    Spacer(minLength: 4)
                    if let at = row.at {
                        Text(at, format: .relative(presentation: .numeric, unitsStyle: .abbreviated))
                            .font(TendType.meta)
                            .monospacedDigit()
                            .foregroundStyle(.tertiary)
                            .help(at.formatted(date: .abbreviated, time: .shortened))
                    }
                }
                Text(verbatim: row.title)
                    .font(TendType.body.weight(.medium))
                    .lineLimit(2)
                    .textSelection(.enabled)
                if let said = row.said?.trimmingCharacters(in: .whitespacesAndNewlines), !said.isEmpty {
                    Text(verbatim: said)
                        .font(TendType.detail)
                        .foregroundStyle(.secondary)
                        .lineLimit(3)
                        .textSelection(.enabled)
                }
                if let verified = row.verifiedBy {
                    Label(verified.text, systemImage: "checkmark.seal")
                        .font(TendType.meta)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
        .accessibilityElement(children: .combine)
    }
}
