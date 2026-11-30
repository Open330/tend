import AppKit
import SwiftUI

// MARK: - Home's first-run box: start a task

/// The pure pieces of Home's empty state (docs/proposals/APPROACHABLE.md,
/// P1): one "Start a task" box and the sessions Tend already sees.
enum FleetStartTask {
    /// The prompt is the task: without one there is nothing to start. Tend
    /// starts every agent a person launches with the provider's permission
    /// prompts off (`bypass_permissions` for primaries), so an agent given a
    /// task acts on it at once: the box asks for that once, explicitly.
    static func canStart(
        prompt: String,
        blocker: OnboardingFirstAgent.Blocker?,
        isStarting: Bool,
        allowsUnattended: Bool
    ) -> Bool {
        allowsUnattended && blocker == nil && !isStarting
            && !prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    /// The person's standing yes, for every later start from this box,
    /// until they untick it.
    static let allowsUnattendedKey = "tend.home.startTask.allowsUnattended"

    /// The draft is cleared after a start only when it is still the text
    /// that was started; anything typed meanwhile stays.
    static func draftAfterStart(current: String, submitted: String) -> String {
        current.trimmingCharacters(in: .whitespacesAndNewlines) == submitted ? "" : current
    }

    /// One existing tmux session on this Mac, as the box lists it.
    struct Session: Identifiable, Equatable, Sendable {
        let id: String
        let name: String
        let windowCount: Int
        let paneCount: Int
        /// The window "Show" opens in Explore.
        let firstWindow: TendWatchWindowIdentity?
    }

    /// This Mac's sessions that have at least one pane, by name. Only shown,
    /// never adopted: nothing here starts, attaches or changes them.
    static func existingSessions(in hosts: [TendWatchHost]) -> [Session] {
        hosts
            .filter(\.host.local)
            .flatMap(\.sessions)
            .compactMap { session -> Session? in
                let panes = session.windows.reduce(0) { $0 + $1.panes.count }
                guard panes > 0 else { return nil }
                return Session(
                    id: session.id,
                    name: session.name.isEmpty ? session.sessionID : session.name,
                    windowCount: session.windows.count,
                    paneCount: panes,
                    firstWindow: session.windows.first?.identity
                )
            }
            .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    /// How many sessions the box lists before pointing at Explore.
    static let sessionLimit = 6
}

/// The folder and draft a task preview was read for.
struct FleetTaskPreviewKey: Hashable, Sendable {
    let folder: String
    let prompt: String
}

/// A launch that failed after its task was saved, for what was submitted.
/// Another checkout choice is a fresh start, not a resume.
struct FleetTaskResume: Equatable {
    let key: FleetTaskPreviewKey
    let checkout: TendTaskStart.Checkout
    let workID: String
}

/// When the box reads the preview again: a new folder or draft, a
/// reconnect, or a refused start.
struct FleetTaskPreviewTrigger: Hashable {
    let key: FleetTaskPreviewKey
    /// Another choice looks again: a saved task resumes only in its own
    /// checkout mode, and the other mode gets a fresh id.
    let checkout: TendTaskStart.Checkout
    let connected: Bool
    let refresh: Int
}

/// Home's switch between the Start a task box and the board: the box while
/// the board is empty, and also while a task is half-typed in it, so a board
/// that fills up meanwhile never throws the text away.
struct FleetStartTaskGate<Box: View, Board: View>: View {
    @ObservedObject var launcher: TendAgentLauncher
    let boardIsEmpty: Bool
    /// Only this Mac's Home holds the box for a draft.
    let holdsDraft: Bool
    @ViewBuilder let box: () -> Box
    @ViewBuilder let board: () -> Board

    var body: some View {
        if boardIsEmpty || (holdsDraft && launcher.holdsHomeTaskDraft) {
            box()
        } else {
            board()
        }
    }
}

/// Home when nothing is on the board: say what to do, pick a project and an
/// agent, start. Uses the same launch as ⌥⌘T and the Welcome Guide's first
/// agent (`defaultAgentStartRequest` + `startAgent`), with the prompt.
struct FleetStartTaskBox: View {
    @ObservedObject var model: AppModel
    @ObservedObject var launcher: TendAgentLauncher
    let isConnected: Bool
    @Environment(\.openWindow) private var openWindow
    @AppStorage(TendPreferences.workDirectoryKey) private var workDirectory = ""
    @AppStorage(FleetStartTask.allowsUnattendedKey) private var allowsUnattended = false
    @State private var folder = ""
    @State private var program: TendAgentProgram?
    @State private var tmuxInstalled: Bool?
    @State private var seeded = false
    /// What a start would do (`tend new --dry-run`), and for which folder
    /// and draft: the id it mints comes from the draft, so routes match the
    /// start exactly.
    @State private var preview: TendTaskStart.Preview?
    @State private var previewedFor: FleetTaskPreviewKey?
    @State private var previewFailed = false
    /// Bumped to look again (a refused start, Check Again).
    @State private var previewRefresh = 0
    /// A launch that failed after its task was saved: Start again resumes
    /// that task for the same folder and draft instead of making another.
    @State private var resume: FleetTaskResume?
    /// False from the moment a new look starts until it lands: Start never
    /// uses a preview that is being replaced.
    @State private var previewIsFresh = false
    /// The person's choice for this project, remembered per checkout root.
    @State private var checkout: TendTaskStart.Checkout = .here
    /// The yes to starting in a checkout another task is working in; asked
    /// every time, never remembered.
    @State private var confirmsSharedCheckout = false

    init(model: AppModel, isConnected: Bool) {
        self.model = model
        self.launcher = model.agentLauncher
        self.isConnected = isConnected
    }

    private var installed: [TendAgentProgram]? {
        launcher.installedPrograms.map { names in TendAgentProgram.allCases.filter { names.contains($0.rawValue) } }
    }

    private var expandedFolder: String {
        (folder.trimmingCharacters(in: .whitespacesAndNewlines) as NSString).expandingTildeInPath
    }

    private var folderExists: Bool {
        var isDirectory: ObjCBool = false
        return expandedFolder.hasPrefix("/")
            && FileManager.default.fileExists(atPath: expandedFolder, isDirectory: &isDirectory)
            && isDirectory.boolValue
    }

    private var blocker: OnboardingFirstAgent.Blocker? {
        // tendd without `agent_start_v1` still starts a local agent through
        // the bundled CLI (`startAgent`), so only "not read yet" holds it.
        OnboardingFirstAgent.blocker(
            isConnected: isConnected,
            supportsAgentStart: tmuxInstalled == nil ? nil : true,
            installed: installed,
            folderExists: folderExists
        )
    }

    private var selectedProgram: TendAgentProgram? {
        guard let installed else { return nil }
        if let program, installed.contains(program) { return program }
        return OnboardingFirstAgent.defaultProgram(
            preferred: launcher.rememberedDefaults.program(guide: launcher.launchSettings?.legacyGuide),
            installed: installed
        )
    }

    private var prompt: String { launcher.homeTaskDraft }

    private var canStart: Bool {
        selectedProgram != nil && FleetStartTask.canStart(
            prompt: prompt,
            blocker: blocker,
            isStarting: launcher.isStarting,
            allowsUnattended: allowsUnattended
        ) && (!startsTask || (taskPreview != nil && taskPreview?.blocked == nil
            && (!TendTaskStart.needsSharedConfirmation(choice: effectiveCheckout, preview: taskPreview) || confirmsSharedCheckout)))
    }

    /// With tmux the box starts a task (one Work, one agent); without it,
    /// a plain agent as before (Task contract, "No tmux").
    private var startsTask: Bool { tmuxInstalled == true }

    private var previewKey: FleetTaskPreviewKey {
        FleetTaskPreviewKey(folder: expandedFolder, prompt: prompt.trimmingCharacters(in: .whitespacesAndNewlines))
    }

    /// The preview for exactly this folder and draft: what Start may use.
    private var taskPreview: TendTaskStart.Preview? {
        previewIsFresh && previewedFor == previewKey ? preview : nil
    }

    /// The saved task Start resumes: the same folder, draft and checkout.
    private var resumingWorkID: String? {
        resume.flatMap { $0.key == previewKey && $0.checkout == effectiveCheckout ? $0.workID : nil }
    }

    /// The preview for this folder, possibly for an older draft: what the
    /// box shows while a fresh one loads, so typing does not flicker it.
    private var shownPreview: TendTaskStart.Preview? {
        previewedFor?.folder == expandedFolder ? preview : nil
    }

    private var effectiveCheckout: TendTaskStart.Checkout {
        TendTaskStart.effectiveCheckout(remembered: checkout, preview: taskPreview)
    }

    private var sessions: [FleetStartTask.Session] {
        FleetStartTask.existingSessions(in: model.executionSnapshot.watchHosts)
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: TendSpace.xl) {
                VStack(alignment: .leading, spacing: TendSpace.s) {
                    Text("Start a task")
                        .font(TendType.page)
                    Text("Pick a project, say what needs to get done, and an agent starts on it. When it needs you, the task shows up in Your turn.")
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }

                taskBox

                if !sessions.isEmpty {
                    existingSessions
                }

                HStack(spacing: TendSpace.m) {
                    Text("More ways to start:")
                        .foregroundStyle(.secondary)
                    Button("Start Work with a team…") { model.presentWorkStart() }
                        .buttonStyle(.link)
                        .disabled(!isConnected)
                    // The task stays here: the sheet starts its own agent and
                    // never inherits a prompt past this box's consent.
                    Button("New Agent…") { model.presentNewAgent() }
                        .buttonStyle(.link)
                        .disabled(!isConnected)
                    Button("Take the tour") {
                        openWindow(id: OnboardingPreferences.windowID)
                        NSApp.activate(ignoringOtherApps: true)
                    }
                    .buttonStyle(.link)
                }
                .font(TendType.detail)
            }
            .frame(maxWidth: 620, alignment: .leading)
            .padding(32)
            .frame(maxWidth: .infinity)
        }
        .onAppear(perform: seed)
        .task {
            if launcher.launchSettings == nil { await model.loadAgentLaunchSettings() }
            await detectTools(force: false)
        }
        // An agent CLI or tmux installed while Tend was in the background
        // counts as soon as Tend is back in front.
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            guard installed?.isEmpty == true || tmuxInstalled == false else { return }
            Task { await detectTools(force: true) }
        }
    }

    /// Agent CLIs (shared with the New Agent sheet) and tmux. `force`
    /// probes again even when an earlier probe found nothing.
    private func detectTools(force: Bool) async {
        if force || launcher.installedPrograms == nil {
            let found = await InstalledTools.detect(InstalledTools.agentPrograms)
            launcher.installedPrograms = Set(found.map(\.name))
        }
        if force || tmuxInstalled == nil {
            tmuxInstalled = !(await InstalledTools.detect(["tmux"])).isEmpty
        }
    }

    private var taskBox: some View {
        VStack(alignment: .leading, spacing: TendSpace.l) {
            TextEditor(text: $launcher.homeTaskDraft)
                .font(TendType.body)
                .scrollContentBackground(.hidden)
                .frame(minHeight: 96)
                .overlay(alignment: .topLeading) {
                    if prompt.isEmpty {
                        Text("What needs to get done? For example: fix the login timeout on slow networks and add a test.")
                            .foregroundStyle(.secondary)
                            .padding(.top, 1)
                            .padding(.leading, 5)
                            .allowsHitTesting(false)
                    }
                }
                .accessibilityLabel(Text("Task"))

            Divider()

            VStack(alignment: .leading, spacing: TendSpace.s) {
                Text("Project")
                    .font(TendType.detail.weight(.semibold))
                HStack(spacing: TendSpace.s) {
                    TextField("Project folder", text: $folder)
                        .tendFieldChrome()
                    Button("Choose…", action: chooseFolder)
                        .buttonStyle(.tendSecondary)
                }
                if !folder.isEmpty, !folderExists {
                    Text("This folder does not exist on this Mac.")
                        .font(TendType.detail)
                        .foregroundStyle(.red)
                }
            }

            if startsTask, folderExists {
                checkoutChoice
            } else if tmuxInstalled == false {
                Text("tmux is not installed, so this starts a plain agent in its own window. With tmux, Start makes a task you can follow and answer on Home.")
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            VStack(alignment: .leading, spacing: TendSpace.s) {
                Text("Agent")
                    .font(TendType.detail.weight(.semibold))
                if let installed, !installed.isEmpty, let selectedProgram {
                    TendSegmented(
                        selection: Binding(get: { selectedProgram }, set: { program = $0 }),
                        options: installed,
                        label: { Text(verbatim: $0.displayName) },
                        logo: { $0.logo }
                    )
                } else if installed == nil {
                    HStack(spacing: TendSpace.s) {
                        ProgressView().controlSize(.small)
                        Text("Looking for agent CLIs…")
                            .font(TendType.detail)
                            .foregroundStyle(.secondary)
                    }
                } else {
                    HStack(alignment: .firstTextBaseline, spacing: TendSpace.s) {
                        Text("No agent CLI was found on this Mac. Install Claude Code, Codex, Antigravity CLI or opencode; the tour shows how.")
                            .font(TendType.detail)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                        Button("Check Again") { Task { await detectTools(force: true) } }
                            .buttonStyle(.tendSecondary)
                            .controlSize(.small)
                    }
                }
            }

            VStack(alignment: .leading, spacing: TendSpace.xs) {
                Toggle("Start agents from Home without permission prompts", isOn: $allowsUnattended)
                    .toggleStyle(.checkbox)
                Text("Claude Code and Antigravity CLI start with --dangerously-skip-permissions, Codex with --yolo. The agent then edits files and runs commands with your access, not only in the project folder, and does not ask first. Tend remembers this for later starts here; untick it to stop.")
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.leading, 20)
            }

            HStack(spacing: TendSpace.m) {
                Button {
                    start()
                } label: {
                    Label("Start", systemImage: "play.fill")
                }
                .buttonStyle(.tendPrimary)
                .keyboardShortcut(.return, modifiers: .command)
                .disabled(!canStart)
                if launcher.isStarting {
                    ProgressView().controlSize(.small)
                    if let status = launcher.status {
                        Text(status)
                            .font(TendType.detail)
                            .foregroundStyle(.secondary)
                    }
                } else if let blocker, blocker != .checking {
                    Label { blockerMessage(blocker) } icon: { Image(systemName: "info.circle") }
                        .font(TendType.detail)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            if let error = launcher.error, !launcher.isStarting {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(TendType.detail)
                    .foregroundStyle(.red)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(16)
        .background(RoundedRectangle(cornerRadius: 12).fill(.background))
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.separator))
    }

    /// "Use this checkout" / "Use a separate worktree", with one line on
    /// what each does here (Task contract, "Checkout choice").
    @ViewBuilder
    private var checkoutChoice: some View {
        VStack(alignment: .leading, spacing: TendSpace.s) {
            Text("Where it runs")
                .font(TendType.detail.weight(.semibold))
            if let preview = shownPreview {
                let unavailable = TendTaskStart.worktreeUnavailable(preview)
                TendSegmented(
                    selection: Binding(
                        get: { effectiveCheckout },
                        set: { choice in
                            // The look was for the other choice: Start waits
                            // for the one this change triggers.
                            previewIsFresh = choice == effectiveCheckout && previewIsFresh
                            checkout = choice
                            confirmsSharedCheckout = false
                            TendTaskStart.remember(choice, root: preview.source, in: launcher.defaults)
                        }
                    ),
                    // No worktree here: only the choice that can run.
                    options: unavailable == nil ? TendTaskStart.Checkout.allCases : [.here],
                    label: { choice in
                        switch choice {
                        case .here: Text("Use this checkout")
                        case .worktree: Text("Use a separate worktree")
                        }
                    }
                )
                .accessibilityLabel(Text("Where it runs"))
                Text(verbatim: TendTaskStart.note(choice: effectiveCheckout, preview: preview))
                    .font(TendType.detail)
                    .foregroundStyle(preview.isBusy && effectiveCheckout == .here ? Color.orange : Color.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                if let unavailable {
                    Text(verbatim: unavailable)
                        .font(TendType.detail)
                        .foregroundStyle(.secondary)
                }
                if TendTaskStart.needsSharedConfirmation(choice: effectiveCheckout, preview: preview) {
                    // Only against the preview Start will use: a yes given to
                    // a look being replaced would carry to another task.
                    Toggle("Start in this checkout anyway", isOn: $confirmsSharedCheckout)
                        .toggleStyle(.checkbox)
                        .font(TendType.detail)
                        .disabled(!previewIsFresh)
                }
                if let blocked = preview.blocked {
                    HStack(alignment: .firstTextBaseline, spacing: TendSpace.s) {
                        Label(blocked.message, systemImage: "info.circle")
                            .font(TendType.detail)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                        Button("Start Work with a team…") { model.presentWorkStart() }
                            .buttonStyle(.link)
                            .font(TendType.detail)
                    }
                }
            } else if previewFailed {
                HStack(alignment: .firstTextBaseline, spacing: TendSpace.s) {
                    Text("Tend could not read this folder. Check that tendd is running and the bundled tend is up to date.")
                        .font(TendType.detail)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    Button("Check Again") { previewRefresh += 1 }
                        .buttonStyle(.tendSecondary)
                        .controlSize(.small)
                }
            } else {
                HStack(spacing: TendSpace.s) {
                    ProgressView().controlSize(.small)
                    Text("Looking at this folder…")
                        .font(TendType.detail)
                        .foregroundStyle(.secondary)
                }
            }
        }
        .task(id: FleetTaskPreviewTrigger(
            key: previewKey, checkout: checkout, connected: isConnected, refresh: previewRefresh
        )) {
            await loadPreview()
        }
    }

    /// Reads what a start of this draft here would do, and the choice
    /// remembered for this project. Typing settles for a moment first.
    private func loadPreview() async {
        let key = previewKey
        let mode = checkout
        // Anything changed: the old look and the yes given for it are over.
        previewIsFresh = false
        confirmsSharedCheckout = false
        guard startsTask, folderExists, isConnected else { return }
        try? await Task.sleep(for: .milliseconds(400))
        guard !Task.isCancelled, key == previewKey else { return }
        let found = await model.previewTask(TendTaskStart.Request(
            prompt: key.prompt, folder: key.folder, agent: selectedProgram,
            workID: resumingWorkID
        ))
        // An answer for another folder, draft or checkout choice is dropped:
        // the look for the current one is on its way.
        guard !Task.isCancelled, key == previewKey, mode == checkout else { return }
        let sameFolder = previewedFor?.folder == key.folder
        preview = found
        previewedFor = found == nil ? nil : key
        previewFailed = found == nil
        previewIsFresh = found != nil
        // A new folder brings back its own remembered choice.
        if !sameFolder {
            checkout = TendTaskStart.rememberedCheckout(root: found?.source, in: launcher.defaults)
        }
    }

    private var existingSessions: some View {
        VStack(alignment: .leading, spacing: TendSpace.s) {
            Text("Your existing sessions")
                .font(TendType.detail.weight(.semibold))
            Text("Tend sees these terminal sessions and leaves them as they are. Agents you start in them show up here on their own.")
                .font(TendType.detail)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            VStack(spacing: 0) {
                ForEach(Array(sessions.prefix(FleetStartTask.sessionLimit).enumerated()), id: \.element.id) { index, session in
                    if index > 0 { Divider() }
                    HStack(spacing: TendSpace.s) {
                        Image(systemName: "terminal")
                            .foregroundStyle(.secondary)
                        Text(verbatim: session.name)
                            .lineLimit(1)
                        Text("\(session.windowCount) windows · \(session.paneCount) panes")
                            .font(TendType.detail)
                            .foregroundStyle(.secondary)
                        Spacer()
                        if let window = session.firstWindow {
                            Button("Show") { model.selectWatchWindow(window) }
                                .buttonStyle(.tendSecondary)
                                .controlSize(.small)
                        }
                    }
                    .padding(.vertical, 6)
                    .padding(.horizontal, 10)
                }
            }
            .background(RoundedRectangle(cornerRadius: 10).fill(Color.secondary.opacity(0.08)))
            if sessions.count > FleetStartTask.sessionLimit {
                Button("\(sessions.count - FleetStartTask.sessionLimit) more in Explore") { model.select(.watch) }
                    .buttonStyle(.link)
                    .font(TendType.detail)
            }
        }
    }

    private func blockerMessage(_ blocker: OnboardingFirstAgent.Blocker) -> Text {
        switch blocker {
        case .notConnected: Text("Available once tendd is connected.")
        case .checking: Text("Checking tendd and your agent CLIs…")
        case .noAgentCLI: Text("Install an agent CLI first.")
        case .daemonTooOld: Text("The running tendd cannot start agents. Update Tend and restart tendd.")
        case .missingFolder: Text("Choose a folder that exists on this Mac.")
        }
    }

    private func seed() {
        guard !seeded else { return }
        seeded = true
        launcher.error = nil
        folder = OnboardingFirstAgent.defaultFolder(
            workDirectory: workDirectory,
            recent: launcher.recentDirectories,
            home: FileManager.default.homeDirectoryForCurrentUser.path
        )
    }

    private func chooseFolder() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.directoryURL = folderExists
            ? URL(fileURLWithPath: expandedFolder, isDirectory: true)
            : FileManager.default.homeDirectoryForCurrentUser
        if panel.runModal() == .OK, let url = panel.url {
            folder = url.path
        }
    }

    /// Starts the task: one Work with one agent (`tend new`), in this
    /// checkout or its own worktree. Its row then shows on Home, which
    /// replaces this box, and the agent's tab opens once its pane shows up.
    /// Without tmux it is the Welcome Guide's plain first agent instead.
    private func start() {
        guard canStart, let program = selectedProgram else { return }
        let cwd = expandedFolder
        let text = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        let placement = OnboardingFirstAgent.placement(
            remembered: launcher.rememberedDefaults.placement,
            tmuxInstalled: tmuxInstalled ?? false
        )
        if startsTask {
            let key = previewKey
            let choice = effectiveCheckout
            let resuming = resumingWorkID
            let request = TendTaskStart.Request(
                prompt: text,
                folder: cwd,
                agent: program,
                checkout: choice,
                sharedCheckout: confirmsSharedCheckout,
                bypassPermissions: allowsUnattended,
                expectHead: resuming == nil ? taskPreview?.headCommit : nil,
                workID: resuming ?? taskPreview?.workID
            )
            // The yes was for this one start, and this look is used up.
            confirmsSharedCheckout = false
            previewIsFresh = false
            Task {
                guard let failure = await model.startTask(request) else {
                    resume = nil
                    launcher.homeTaskDraft = FleetStartTask.draftAfterStart(current: launcher.homeTaskDraft, submitted: text)
                    previewRefresh += 1
                    return
                }
                if let saved = failure.savedWorkID {
                    resume = FleetTaskResume(key: key, checkout: choice, workID: saved)
                }
                // Look again either way: Start needs a fresh preview.
                previewRefresh += 1
            }
            return
        }
        Task {
            let request = await model.defaultAgentStartRequest(
                program: program,
                placement: placement,
                focus: .directory(cwd),
                windowSession: nil,
                cwd: cwd,
                prompt: text
            )
            if await model.startAgent(request) == nil {
                launcher.homeTaskDraft = FleetStartTask.draftAfterStart(current: launcher.homeTaskDraft, submitted: text)
            }
        }
    }
}
