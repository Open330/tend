// What a person does with a task once its result is accepted (C2-C):
// Create PR from the task's own branch, and Clean up the agents and the
// worktree tend made for it. Each shows what it will do first (`tend work
// pr|cleanup --dry-run`) and does only that, re-checked when it runs.
import AppKit
import SwiftUI

// The answers it decodes (`TendTaskFinish`) are shared with the iOS app.

extension TendTaskFinish {
    /// `tend work pr|cleanup <workspace>/<work> --json`, previewing or
    /// carrying the preview's token.
    static func arguments(_ command: String, _ identity: TendWorkIdentity, token: String?) -> [String] {
        var args = ["work", command, "\(identity.workspaceID)/\(identity.workID)", "--json"]
        if let token { args += ["--expect", token] } else { args.append("--dry-run") }
        return args
    }
}

extension AppModel {
    /// Runs `tend work pr|cleanup` with the bundled CLI and decodes its JSON.
    func runTaskFinish<Value: Decodable>(_ command: String, _ identity: TendWorkIdentity, token: String?) async throws -> Value {
        let data = try await Self.runTaskCLI(
            TendTaskFinish.arguments(command, identity, token: token),
            socketPath: client.socketPath
        )
        return try JSONDecoder().decode(Value.self, from: data)
    }
}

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

    func check(_ identity: TendWorkIdentity, model: AppModel) async {
        let newest = try? await model.client.newestTaskResult(identity)
        let done = newest?.disposition?.kind == "accepted" && newest?.workClose?.isDone == true
        if accepted != done { accepted = done }
    }

    func preview(_ command: String, _ identity: TendWorkIdentity, model: AppModel) async {
        loading = true
        failure = nil
        outcome = nil
        defer { loading = false }
        do {
            if command == "pr" {
                let preview: TendTaskFinish.PRPreview = try await model.runTaskFinish("pr", identity, token: nil)
                panel = .pr(preview)
            } else {
                let preview: TendTaskFinish.CleanupPreview = try await model.runTaskFinish("cleanup", identity, token: nil)
                panel = .cleanup(preview)
            }
        } catch {
            failure = error.localizedDescription
        }
    }

    func confirm(_ identity: TendWorkIdentity, model: AppModel) async {
        guard let panel else { return }
        loading = true
        failure = nil
        defer { loading = false }
        do {
            switch panel {
            case .pr(let preview):
                let made: TendTaskFinish.PRCreated = try await model.runTaskFinish("pr", identity, token: preview.token)
                openedURL = URL(string: made.url)
                outcome = made.created
                    ? String(localized: "Opened a pull request.")
                    : String(localized: "A pull request from this branch is already open.")
            case .cleanup(let preview):
                let done: TendTaskFinish.CleanupDone = try await model.runTaskFinish("cleanup", identity, token: preview.token)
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
        } catch {
            failure = error.localizedDescription
        }
    }
}

/// On a task whose result was accepted: Create PR… and Clean up…, each
/// previewed before it runs. Only for a task on this Mac.
struct TaskFinishRow: View {
    let identity: TendWorkIdentity
    @ObservedObject var model: AppModel
    /// Changes when the task's open results do, so an Accept on its card
    /// is read back here.
    var refresh: String = ""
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
                        Button("Create PR…") { Task { await finish.preview("pr", identity, model: model) } }
                            .buttonStyle(.tendSecondary)
                            .controlSize(.small)
                            .disabled(finish.loading)
                            .help(String(localized: "See where the task's branch would be pushed, then open a pull request"))
                        Button("Clean up…") { Task { await finish.preview("cleanup", identity, model: model) } }
                            .buttonStyle(.tendGhost)
                            .controlSize(.small)
                            .disabled(finish.loading)
                            .help(String(localized: "See what would close and what stays, then close the agents tend started and remove the clean worktree"))
                    }
                    if let panel = finish.panel { panelView(panel) }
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
        .task(id: "\(identity.id)|\(refresh)") { await finish.check(identity, model: model) }
    }

    @ViewBuilder
    private func panelView(_ panel: TaskFinishModel.Panel) -> some View {
        VStack(alignment: .leading, spacing: 6) {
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
                HStack(spacing: 6) {
                    Spacer(minLength: 0)
                    Button("Cancel") { finish.panel = nil }
                        .buttonStyle(.tendGhost)
                    if let existing = preview.existingURL.flatMap(URL.init(string:)) {
                        Button("Open Pull Request") { NSWorkspace.shared.open(existing) }
                            .buttonStyle(.tendPrimary)
                    } else if preview.enabled {
                        Button("Create PR") { Task { await finish.confirm(identity, model: model) } }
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
                        Button("Clean up") { Task { await finish.confirm(identity, model: model) } }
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
