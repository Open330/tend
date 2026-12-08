import Foundation

// MARK: - Start a task: the Task contract on the Mac

/// Home's Start a task, as the Task contract defines it
/// (docs/proposals/APPROACHABLE.md): one Work, one agent, in this checkout
/// or its own worktree. The app runs the same `tend new` the CLI does.
enum TendTaskStart {
    /// Where the task runs.
    enum Checkout: String, Codable, CaseIterable, Sendable {
        case here
        case worktree
    }

    struct Request: Equatable, Sendable {
        var prompt: String
        var folder: String
        var agent: TendAgentProgram?
        var checkout: Checkout = .here
        var sharedCheckout = false
        var bypassPermissions = false
        /// The preview's `head_commit`: `tend new` refuses when it moved.
        var expectHead: String?
        /// The id the preview minted, or the saved task a failed launch
        /// left: starting with it matches the preview's routes exactly and
        /// resumes that task instead of making another.
        var workID: String?

        /// `tend new … --json [--dry-run] -- <prompt>`. The prompt goes
        /// after `--` so one that looks like a flag stays text.
        func arguments(dryRun: Bool) -> [String] {
            var arguments = ["new", "--json", "--cwd", folder]
            if dryRun { arguments.append("--dry-run") }
            if let agent { arguments += ["--agent", agent.rawValue] }
            if checkout == .worktree { arguments.append("--worktree") }
            if sharedCheckout, checkout == .here { arguments.append("--shared-checkout") }
            if bypassPermissions { arguments.append("--yes") }
            if let expectHead, !dryRun { arguments += ["--expect-head", expectHead] }
            if let workID { arguments += ["--work-id", workID] }
            // The preview mints its id from the real draft, as the start will.
            let text = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
            arguments += ["--", text.isEmpty ? "task" : text]
            return arguments
        }
    }

    struct BusyTask: Decodable, Equatable, Sendable {
        let workspaceID: String
        let workID: String
        let title: String?

        enum CodingKeys: String, CodingKey {
            case workspaceID = "workspace_id"
            case workID = "work_id"
            case title
        }

        var label: String { title ?? workID }
    }

    struct WorktreePreview: Decodable, Equatable, Sendable {
        let path: String
        let branch: String
        let base: String
    }

    struct Blocked: Decodable, Equatable, Sendable {
        let reason: String
        let message: String
    }

    /// What a start would do (`tend new --dry-run --json`).
    struct Preview: Decodable, Equatable, Sendable {
        let selected: String
        let source: String?
        let branch: String?
        let headCommit: String?
        let dirty: Bool
        let busyWith: [BusyTask]
        let recommendWorktree: Bool
        let worktree: WorktreePreview?
        /// `not_git` or `unborn`: no separate worktree from here.
        let worktreeBlocked: String?
        let blocked: Blocked?
        let agent: String?
        /// The id this preview minted; absent from an older `tend`.
        let workID: String?
        /// What the provider may ask on a first start ("what you'll see
        /// next"); absent from an older `tend`.
        let firstRun: [TendFirstRun.Step]?

        enum CodingKeys: String, CodingKey {
            case selected, source, branch, dirty, worktree, blocked, agent
            case workID = "work_id"
            case firstRun = "first_run"
            case headCommit = "head_commit"
            case busyWith = "busy_with"
            case recommendWorktree = "recommend_worktree"
            case worktreeBlocked = "worktree_blocked"
        }

        var isGit: Bool { source != nil }
        var isBusy: Bool { !busyWith.isEmpty }
    }

    struct Identity: Codable, Equatable, Sendable {
        let workspaceID: String
        let workID: String

        enum CodingKeys: String, CodingKey {
            case workspaceID = "workspace_id"
            case workID = "work_id"
        }
    }

    struct CheckoutRecord: Decodable, Equatable, Sendable {
        let mode: String
        let path: String
        let branch: String?
        let base: String?
    }

    /// `tend new --json`.
    struct Result: Decodable, Equatable, Sendable {
        let identity: Identity
        let checkout: CheckoutRecord
        let execution: TendAgentStartResult?
        let pane: String?
        let needsYou: Bool
        let reused: Bool

        enum CodingKeys: String, CodingKey {
            case identity, checkout, execution, pane, reused
            case needsYou = "needs_you"
        }

        /// What the app opens: the launch, or the kept/running pane.
        var agentResult: TendAgentStartResult? {
            if let execution { return execution }
            guard let pane else { return nil }
            return TendAgentStartResult(
                host: "tmux", agent: "", placement: "pane", pane: pane, session: nil,
                window: nil, name: nil, cwd: checkout.path, promptSupplied: true, fleetHost: nil
            )
        }
    }

    /// `{"error": {…}}` that `tend new --json` prints when it fails.
    struct Failure: Decodable, Equatable, Sendable, LocalizedError {
        let identity: Identity?
        let pane: String?
        let message: String

        private struct Envelope: Decodable { let error: Failure }

        var errorDescription: String? { message }

        /// A failure after the task was saved: a retry resumes this id.
        var savedWorkID: String? { identity?.workID }

        /// The start was refused for something the preview shows: look again.
        var wantsFreshPreview: Bool {
            message.contains("working in this checkout") || message.contains("changed since you looked")
                || message.contains("manages this checkout") || message.contains("Fleet placement")
        }

        static func decode(_ data: Data) -> Failure? {
            try? JSONDecoder().decode(Envelope.self, from: data).error
        }
    }

    // MARK: Remembered choice

    static func checkoutKey(root: String) -> String { "tend.task.checkoutMode.\(root)" }

    /// The last choice made for this project; a new project starts here.
    static func rememberedCheckout(root: String?, in defaults: UserDefaults) -> Checkout {
        guard let root,
              let raw = defaults.string(forKey: checkoutKey(root: root)),
              let choice = Checkout(rawValue: raw)
        else { return .here }
        return choice
    }

    static func remember(_ choice: Checkout, root: String?, in defaults: UserDefaults) {
        guard let root else { return }
        defaults.set(choice.rawValue, forKey: checkoutKey(root: root))
    }

    /// The choice the box shows: the remembered one, but never a worktree
    /// where none can be made.
    static func effectiveCheckout(remembered: Checkout, preview: Preview?) -> Checkout {
        guard let preview else { return remembered }
        if remembered == .worktree, preview.worktreeBlocked != nil || preview.worktree == nil { return .here }
        return remembered
    }

    /// Starting here while another task works in this checkout needs a yes
    /// each time, even with "this checkout" remembered.
    static func needsSharedConfirmation(choice: Checkout, preview: Preview?) -> Bool {
        choice == .here && preview?.isBusy == true
    }

    /// One line under the choice: where it runs and what to expect.
    static func note(choice: Checkout, preview: Preview) -> String {
        switch choice {
        case .here:
            if let busy = preview.busyWith.first {
                let base = preview.worktree?.base ?? preview.branch ?? ""
                return String(localized: "\(busy.label) is already working in this checkout. A separate worktree is recommended; it starts from \(base).")
            }
            if let branch = preview.branch {
                return String(localized: "The agent works in this folder, on \(branch). Its changes are counted from now.")
            }
            if preview.isGit {
                return String(localized: "The agent works in this folder. Its changes are counted from now.")
            }
            return String(localized: "The agent works in this folder. It is not a Git checkout, so Tend cannot show its changes.")
        case .worktree:
            guard let worktree = preview.worktree else {
                return worktreeUnavailable(preview) ?? ""
            }
            if preview.dirty {
                return String(localized: "A new branch from \(worktree.base)'s last commit, in its own folder. Uncommitted changes here stay behind, and dependencies may need installing there.")
            }
            return String(localized: "A new branch from \(worktree.base), in its own folder next to this one.")
        }
    }

    /// Why "Use a separate worktree" is off, or nil when it is available.
    static func worktreeUnavailable(_ preview: Preview) -> String? {
        switch preview.worktreeBlocked {
        case "not_git": String(localized: "A separate worktree needs a Git checkout.")
        case "unborn": String(localized: "A separate worktree needs a first commit.")
        default: nil
        }
    }
}

// MARK: - Running it

extension AppModel {
    /// `tend new --dry-run --json`: what a start in `folder` would do.
    func previewTask(_ request: TendTaskStart.Request) async throws -> TendTaskStart.Preview {
        let config = try await client.readDaemonConfig()
        let data = try await Self.runTaskCLI(
            request.arguments(dryRun: true), socketPath: client.socketPath, configPath: config.path
        )
        return try JSONDecoder().decode(TendTaskStart.Preview.self, from: data)
    }

    /// Starts the task and, once its pane shows up, opens it, the same way
    /// a new agent opens, attached and focused for its startup dialogs, and
    /// back to the task on Home once they are answered (C9-B). Returns nil on success, else the failure (its
    /// message is shown in the box).
    @discardableResult
    func startTask(_ request: TendTaskStart.Request) async -> TendTaskStart.Failure? {
        func refused(_ message: String) -> TendTaskStart.Failure {
            TendTaskStart.Failure(identity: nil, pane: nil, message: message)
        }
        guard isConnected else { return refused(String(localized: "Connect to tendd first.")) }
        guard !agentLauncher.isStarting else { return refused(String(localized: "An agent is starting")) }
        let existingPanes = Set(
            executionSnapshot.watchHosts
                .flatMap(\.sessions).flatMap(\.windows).flatMap(\.panes)
                .map(\.id)
        )
        agentLauncher.isStarting = true
        isStartingAgent = true
        agentLauncher.error = nil
        agentLauncher.status = request.checkout == .worktree
            ? String(localized: "Making a worktree and starting the agent…")
            : String(localized: "Starting the agent…")
        defer {
            agentLauncher.isStarting = false
            isStartingAgent = false
            agentLauncher.status = nil
        }
        do {
            let config = try await client.readDaemonConfig()
            let data = try await Self.runTaskCLI(
                request.arguments(dryRun: false), socketPath: client.socketPath, configPath: config.path
            )
            let result = try JSONDecoder().decode(TendTaskStart.Result.self, from: data)
            TendRecentAgentDirectories.record(request.folder, in: agentLauncher.defaults)
            if let opened = result.agentResult {
                let hostAlias = localHostAlias
                Task { [weak self] in
                    await self?.openStartedAgent(
                        opened, hostAlias: hostAlias, excluding: result.reused ? [] : existingPanes, handsOffDialogs: true
                    )
                }
            }
            return nil
        } catch {
            let failure = error as? TendTaskStart.Failure ?? refused(error.localizedDescription)
            TendLog.app.error("task start failed: \(failure.message, privacy: .public)")
            agentLauncher.error = failure.message
            return failure
        }
    }

    /// The bundled `tend` reads the connected daemon’s config file. A failure carries the
    /// message from `{"error": …}` on stdout, else the last stderr line.
    nonisolated static func runTaskCLI(_ taskArguments: [String], socketPath: String, configPath: String) async throws -> Data {
        let arguments = ["--config", configPath] + taskArguments
        let executable = bundledTendCLI()
        var environment = TendProviderCredentialStore.augmentPath(ProcessInfo.processInfo.environment)
        environment["TEND_SOCKET"] = socketPath
        let resolved = environment
        return try await Task.detached { () throws -> Data in
            let result = try TendCLIProcess.run(
                executable: executable ?? URL(fileURLWithPath: "/usr/bin/env"),
                arguments: executable == nil ? ["tend"] + arguments : arguments,
                environment: resolved
            )
            guard result.terminationStatus == 0 else {
                if let failure = TendTaskStart.Failure.decode(result.standardOutput) {
                    throw failure
                }
                let reason = String(decoding: result.standardError, as: UTF8.self)
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                    .components(separatedBy: .newlines).last ?? ""
                throw TendIPCError.server(
                    reason.isEmpty ? "tend new exited with \(result.terminationStatus)" : reason
                )
            }
            return result.standardOutput
        }.value
    }
}
