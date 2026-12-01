// After Accept closed a task: Create PR from the task's
// own branch, and Clean up the agents and the worktree tend made for it.
// Each shows what it will do first and does only that, re-checked on the
// host when it runs (`POST /api/device/tasks/…/pr|commit|cleanup`). An
// agent that left its edits uncommitted: Create PR offers to commit exactly
// the task's files first.
import SwiftUI

struct TaskFinishSheet: View {
    let task: FinishedTask
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var pr: TendTaskFinish.PRPreview?
    @State private var cleanup: TendTaskFinish.CleanupPreview?
    @State private var outcome: String?
    @State private var openedURL: URL?
    @State private var problem: String?
    @State private var busy = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Label(String(localized: "Accepted. This task is done."), systemImage: "checkmark.circle.fill")
                        .foregroundStyle(.green)
                    Text(task.title)
                        .font(TendType.body)
                        .foregroundStyle(TendInk.secondary)
                        .lineLimit(3)
                    if model.canFinishTasks && task.hostCanFinish {
                        Text("Runs on \(task.host)").font(TendType.meta)
                    } else {
                        Text("Ask an operator on \(task.host) to finish this task.")
                            .font(TendType.body)
                    }
                }
                if model.canFinishTasks && task.hostCanFinish {
                    finishSections
                }
                if outcome != nil || problem != nil {
                    Section {
                        if let outcome { Text(outcome).font(TendType.body) }
                        if let openedURL { Link(String(localized: "Open Pull Request"), destination: openedURL) }
                        if let problem { Text(problem).font(TendType.body).foregroundStyle(.red) }
                    }
                }
            }
            .navigationTitle(String(localized: "Task done"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(String(localized: "Done")) { dismiss() }
                }
                if busy {
                    ToolbarItem(placement: .topBarLeading) { ProgressView() }
                }
            }
        }
    }

    @ViewBuilder
    private var finishSections: some View {
        Section {
            Button(String(localized: "Create PR…")) { Task { await previewPR() } }
                .disabled(busy)
            if let pr {
                Text(TendTaskFinish.prLine(pr)).font(TendType.body)
                if pr.uncommitted, pr.enabled {
                    Text("Uncommitted changes are not in the pull request.")
                        .font(TendType.meta)
                        .foregroundStyle(.orange)
                }
                if let offer = pr.commit {
                    if !offer.files.isEmpty {
                        Text("Commit them as “\(offer.message)”:").font(TendType.body)
                        ForEach(offer.files, id: \.self) { file in
                            Text(TendTaskFinish.commitLine(file))
                                .font(TendType.meta.monospaced())
                                .lineLimit(1)
                                .truncationMode(.middle)
                        }
                    }
                    ForEach(offer.leftOut, id: \.self) { left in
                        Text(TendTaskFinish.leftOutLine(left))
                            .font(TendType.meta)
                            .foregroundStyle(TendInk.secondary)
                    }
                    if offer.canCommit, pr.existingURL == nil {
                        Button(String(localized: "Commit Them")) { Task { await commit(offer) } }
                            .disabled(busy)
                    }
                }
                if let existing = pr.existingURL.flatMap(URL.init(string:)) {
                    Link(String(localized: "Open Pull Request"), destination: existing)
                } else if pr.enabled {
                    Button(String(localized: "Create PR")) { Task { await createPR(pr) } }
                        .disabled(busy)
                }
            }
        }
        Section {
            Button(String(localized: "Clean up…")) { Task { await previewCleanup() } }
                .disabled(busy)
            if let cleanup {
                ForEach(TendTaskFinish.cleanupLines(cleanup), id: \.self) { line in
                    Text(line).font(TendType.body)
                }
                if !cleanup.nothing {
                    Button(String(localized: "Clean up"), role: .destructive) { Task { await clean(cleanup) } }
                        .disabled(busy)
                }
            }
        }
    }

    private func run<Value: Decodable>(_ command: String, token: String?) async -> Value? {
        busy = true
        problem = nil
        defer { busy = false }
        do {
            return try await model.taskFinish(command, task, token: token)
        } catch {
            let failure = error as? TendTaskFinish.Failure
            if let token, failure?.receipt?.state != "pending" {
                if pr?.token == token || pr?.commit?.token == token { pr = nil }
                if cleanup?.token == token { cleanup = nil }
            }
            if token != nil, case DashboardError.transport = error {
                problem = String(localized: "Check the task on \(task.host) before trying again. Tend could not confirm the outcome.")
            } else {
                problem = error.localizedDescription
            }
            return nil
        }
    }

    private func previewPR() async {
        outcome = nil
        pr = await run("pr", token: nil)
    }

    private func createPR(_ preview: TendTaskFinish.PRPreview) async {
        guard let made: TendTaskFinish.PRCreated = await run("pr", token: preview.token) else { return }
        pr = nil
        openedURL = URL(string: made.url)
        outcome = made.created
            ? String(localized: "Opened a pull request.")
            : String(localized: "A pull request from this branch is already open.")
    }

    private func commit(_ offer: TendTaskFinish.CommitOffer) async {
        guard let done: TendTaskFinish.CommitDone = await run("commit", token: offer.token) else { return }
        await previewPR()
        outcome = String(localized: "Committed \(done.files) files on \(done.branch).")
    }

    private func previewCleanup() async {
        outcome = nil
        cleanup = await run("cleanup", token: nil)
    }

    private func clean(_ preview: TendTaskFinish.CleanupPreview) async {
        guard let done: TendTaskFinish.CleanupDone = await run("cleanup", token: preview.token) else { return }
        cleanup = nil
        var parts = [String]()
        if !done.closed.isEmpty { parts.append(String(localized: "Closed \(done.closed.joined(separator: ", ")).")) }
        if let path = done.removedWorktree { parts.append(String(localized: "Removed \(path).")) }
        if let why = done.worktreeKept { parts.append(String(localized: "Kept the worktree: \(why)")) }
        for skipped in done.skipped where skipped.count == 2 {
            parts.append(String(localized: "Left \(skipped[0]): \(skipped[1])"))
        }
        outcome = parts.isEmpty ? String(localized: "Nothing to clean up.") : parts.joined(separator: " ")
    }
}
