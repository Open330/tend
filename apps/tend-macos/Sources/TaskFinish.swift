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
    @Published private(set) var loading = false
    @Published var panel: Panel?
    @Published var outcome: String?
    @Published var openedURL: URL?
    @Published var failure: String?

    func check(_ identity: TendWorkIdentity, host: String?, model: AppModel) async {
        if let host {
            struct Status: Decodable { let accepted: Bool }
            guard let status: Status = try? await model.client.taskFinish("status", identity: identity, host: host),
                  !Task.isCancelled else { return }
            accepted = status.accepted
        } else {
            guard let newest = try? await model.client.newestTaskResult(identity), !Task.isCancelled else { return }
            accepted = newest.disposition?.kind == "accepted" && newest.workClose?.isDone == true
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
            outcome = String(localized: "Committed \(done.files) files on \(done.branch).")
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

/// On a task whose result was accepted: Create PR… and Clean up…, each
/// previewed before it runs on the owning host.
struct TaskFinishRow: View {
    let identity: TendWorkIdentity
    @ObservedObject var model: AppModel
    /// Changes when the task's open results do, so an Accept on its card
    /// is read back here.
    var refresh: String = ""
    var host: TendFleetHostIdentity?
    private var remote: String? { host.flatMap { $0.local ? nil : $0.alias } }
    private var destination: String { host?.alias ?? String(localized: "this Mac") }
    var targetID: String { "\(remote ?? "")|\(identity.id)" }
    @StateObject private var finish = TaskFinishModel()

    var body: some View {
        Group {
            if finish.accepted {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        Image(systemName: "checkmark.circle.fill")
                            .foregroundStyle(.green)
                        Text("Accepted. This task is done.")
                            .font(TendType.detail.weight(.medium))
                            .frame(maxWidth: .infinity, alignment: .leading)
                        if finish.loading { ProgressView().controlSize(.small) }
                        if remote == nil || host?.mode == "control" {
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
                    if remote == nil || host?.mode == "control", let panel = finish.panel { panelView(panel) }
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
            }
        }
        .task(id: "\(identity.id)|\(destination)|\(host?.state ?? "")|\(refresh)") {
            await finish.check(identity, host: remote, model: model)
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
