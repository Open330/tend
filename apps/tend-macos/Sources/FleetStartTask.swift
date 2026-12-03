import AppKit
import SwiftUI

// MARK: - Task composer

/// Logic shared by Start task and Home's existing-session list.
enum FleetStartTask {
    /// A task needs a prompt and an available launcher.
    static func canStart(
        prompt: String,
        blocker: FleetStartBlocker?,
        isStarting: Bool
    ) -> Bool {
        blocker == nil && !isStarting
            && !prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    static func unattendedKey(project: String) -> String {
        "tend.task.runUnattended.\(project)"
    }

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

/// The Start task composer keeps its draft when switching to team options.
struct FleetStartTaskBox: View {
    @ObservedObject var model: AppModel
    @ObservedObject var launcher: TendAgentLauncher
    @Binding var isPresented: Bool
    private var isConnected: Bool { model.isConnected }
    @FocusState private var promptFocused: Bool
    @State private var showsOptions = false
    @State private var showsFirstRun = false
    @AppStorage(TendPreferences.workDirectoryKey) private var workDirectory = ""
    private var folder: String { launcher.taskDraftFolder }
    @State private var program: TendAgentProgram?
    @State private var tmuxInstalled: Bool?
    /// Homebrew, when the tmux fix can be one press.
    @State private var brew: String?
    @State private var installingTmux = false
    @State private var tmuxInstallError: String?
    /// Sign-in and folder trust for the selected agent, from its own files.
    @State private var provider = FleetProviderReadiness.unknown
    /// Bumped to read sign-in and trust again (Check Again, coming back).
    @State private var readinessRefresh = 0
    @State private var readinessTarget: FleetStartReadinessKey?
    /// Folders where the person chose to answer the trust prompt in the
    /// agent's own tab instead.
    @State private var trustAnsweredInAgent: Set<String> = []
    @State private var seeded = false
    /// What a start would do (`tend new --dry-run`), and for which folder
    /// and draft: the id it mints comes from the draft, so routes match the
    /// start exactly.
    @State private var preview: TendTaskStart.Preview?
    @State private var previewedFor: FleetTaskPreviewKey?
    @State private var previewFailure: String?
    /// Bumped to look again (a refused start, Check Again).
    @State private var previewRefresh = 0
    /// False from the moment a new look starts until it lands: Start never
    /// uses a preview that is being replaced.
    @State private var previewIsFresh = false
    /// The person's choice for this project, remembered per checkout root.
    @State private var checkout: TendTaskStart.Checkout = .here
    /// The yes to starting in a checkout another task is working in; asked
    /// every time, never remembered.
    @State private var confirmsSharedCheckout = false

    init(model: AppModel, isPresented: Binding<Bool>) {
        self.model = model
        self.launcher = model.agentLauncher
        _isPresented = isPresented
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

    private var blocker: FleetStartBlocker? {
        // tendd without `agent_start_v1` still starts through the bundled
        // CLI, so only "not read yet" holds it.
        FleetStartReadiness.blocker(
            base: OnboardingFirstAgent.blocker(
                isConnected: isConnected,
                supportsAgentStart: tmuxInstalled == nil ? nil : true,
                installed: installed,
                folderExists: folderExists
            ),
            tmuxInstalled: tmuxInstalled,
            brew: brew,
            program: selectedProgram,
            provider: provider,
            trustAcknowledged: trustAnsweredInAgent.contains(expandedFolder)
        )
    }

    /// Trust is read for "Use this checkout" only: a new worktree's folder
    /// does not exist yet, and the agent asks in its own tab there.
    private var readinessKey: FleetStartReadinessKey {
        FleetStartReadinessKey(
            program: selectedProgram,
            folder: folderExists && checkout == .here ? expandedFolder : nil,
            gitRoot: checkout == .here ? shownPreview?.source : nil,
            refresh: readinessRefresh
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

    private var unattendedPreference: Binding<Bool> {
        let project = expandedFolder
        let key = FleetStartTask.unattendedKey(project: project)
        return Binding(
            get: { launcher.defaults.bool(forKey: key) },
            set: { value in
                guard !project.isEmpty else { return }
                launcher.defaults.set(value, forKey: key)
                launcher.objectWillChange.send()
            }
        )
    }

    private var canStart: Bool {
        selectedProgram != nil && FleetStartTask.canStart(
            prompt: prompt,
            blocker: blocker,
            isStarting: launcher.isStarting
        ) && (!startsTask || (taskPreview != nil && taskPreview?.blocked == nil
            && (!TendTaskStart.needsSharedConfirmation(choice: effectiveCheckout, preview: taskPreview) || confirmsSharedCheckout)))
    }

    /// The box starts a task (one Work, one agent in tmux). Without tmux
    /// it says so and how to install it; a plain agent without tmux is
    /// Explore's Start Agent, never a silent switch here.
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
        launcher.taskResume.flatMap { $0.key == previewKey && $0.checkout == effectiveCheckout ? $0.workID : nil }
    }

    /// The preview for this folder, possibly for an older draft: what the
    /// box shows while a fresh one loads, so typing does not flicker it.
    private var shownPreview: TendTaskStart.Preview? {
        previewedFor?.folder == expandedFolder ? preview : nil
    }

    private var effectiveCheckout: TendTaskStart.Checkout {
        TendTaskStart.effectiveCheckout(remembered: checkout, preview: taskPreview)
    }

    var body: some View {
        Group {
            if model.workStartUsesTeam {
                WorkStartView(
                    model: model,
                    isPresented: $isPresented,
                    taskBody: $launcher.homeTaskDraft,
                    selectedFolder: seeded ? $launcher.taskDraftFolder : nil
                )
            } else {
                quickTask
            }
        }
        .interactiveDismissDisabled(model.isStartingWork || launcher.isStarting)
    }

    private var quickTask: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: TendSpace.l) {
                Text("Start task")
                    .font(TendType.page)
                taskBox
                DisclosureGroup("Task options", isExpanded: $showsOptions) {
                    Button("Use a team or route") { model.presentWorkStart() }
                        .buttonStyle(.tendSecondary)
                        .disabled(launcher.isStarting || !isConnected)
                }
                HStack {
                    MacUsageGuideButton(title: "First task help", topic: "first-task")
                        .buttonStyle(.link)
                    Spacer()
                    Button("Cancel") { isPresented = false }
                        .disabled(launcher.isStarting)
                }
            }
            .padding(24)
        }
        .frame(width: 620, height: 640)
        .onAppear(perform: seed)
        .task {
            if launcher.launchSettings == nil { await model.loadAgentLaunchSettings() }
            await detectTools(force: false)
        }
        // An agent CLI or tmux installed while Tend was in the background
        // counts as soon as Tend is back in front.
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            if provider.signedIn == false || provider.trusted == false { readinessRefresh += 1 }
            guard installed?.isEmpty == true || tmuxInstalled == false else { return }
            Task { await detectTools(force: true) }
        }
        .task(id: readinessKey) { await readReadiness(readinessKey) }
    }

    /// Reads the selected agent's sign-in and trust, and keeps reading
    /// every few seconds while one of them holds Start, so finishing it in
    /// a shell tab brings the box back to Start by itself.
    private func readReadiness(_ key: FleetStartReadinessKey) async {
        // What was read for another agent or folder says nothing here; a
        // refresh of the same keeps it until the new read lands.
        let target = FleetStartReadinessKey(program: key.program, folder: key.folder, gitRoot: key.gitRoot, refresh: 0)
        if readinessTarget != target {
            readinessTarget = target
            provider = .unknown
        }
        guard let program = key.program else { return }
        // Typing a folder settles first, like the preview.
        try? await Task.sleep(for: .milliseconds(400))
        guard !Task.isCancelled else { return }
        let directories = await InstalledTools.searchDirectories()
        let launcher = InstalledTools.resolve(program.rawValue, in: directories)
        let environment = await FleetStartReadiness.agentEnvironment()
        while !Task.isCancelled {
            var loginStatus: Bool?
            if program == .codex, let launcher, let environment,
               !FleetStartReadiness.isAccountShim(launcher) {
                loginStatus = await FleetStartReadiness.codexLoginStatus(launcher: launcher, environment: environment)
            }
            let read = FleetStartReadiness.readiness(
                program: program,
                launcher: launcher,
                folder: key.folder,
                gitRoot: key.gitRoot,
                home: FileManager.default.homeDirectoryForCurrentUser.path,
                environment: environment,
                codexLoginStatus: loginStatus,
                read: { FileManager.default.contents(atPath: $0) },
                exists: { FileManager.default.fileExists(atPath: $0) }
            )
            guard !Task.isCancelled else { return }
            provider = read
            guard read.signedIn == false || read.trusted == false else { return }
            try? await Task.sleep(for: .seconds(3))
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
            brew = FleetStartReadiness.brewPath { FileManager.default.isExecutableFile(atPath: $0) }
        }
    }

    /// `brew install tmux`, then looks again; the draft stays.
    private func installTmux(brew: String) {
        guard !installingTmux else { return }
        installingTmux = true
        tmuxInstallError = nil
        Task {
            let failure = await FleetStartReadiness.installTmux(brew: brew)
            tmuxInstallError = failure
            await detectTools(force: true)
            installingTmux = false
        }
    }

    private var taskBox: some View {
        VStack(alignment: .leading, spacing: TendSpace.l) {
            TextEditor(text: $launcher.homeTaskDraft)
                .focused($promptFocused)
                .font(TendType.body)
                .scrollContentBackground(.hidden)
                .frame(height: 96)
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
                .accessibilityIdentifier("tend.startTask.draft")

            Divider()

            VStack(alignment: .leading, spacing: TendSpace.s) {
                Text("Project")
                    .font(TendType.detail.weight(.semibold))
                HStack(spacing: TendSpace.s) {
                    TextField("Project folder", text: $launcher.taskDraftFolder)
                        .tendFieldChrome()
                        .accessibilityIdentifier("tend.startTask.folder")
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
            }

            VStack(alignment: .leading, spacing: TendSpace.s) {
                Text("Agent")
                    .font(TendType.detail.weight(.semibold))
                if let installed, !installed.isEmpty, let selectedProgram {
                    TendSegmented(
                        selection: Binding(get: { selectedProgram }, set: { program = $0 }),
                        options: installed,
                        label: { Text(verbatim: $0.pickerTitle) },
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
                        Text("No agent CLI was found on this Mac.")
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
                Toggle("Run unattended", isOn: unattendedPreference)
                    .toggleStyle(.checkbox)
                    .disabled(!folderExists)
                Text("Skips permission prompts for this project. The agent can edit files and run commands with your access.")
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.leading, 20)
            }

            if let blocker, let fix = blockerFix(blocker) {
                fix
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
                .accessibilityIdentifier("tend.startTask.start")
                if launcher.isStarting {
                    ProgressView().controlSize(.small)
                    if let status = launcher.status {
                        Text(status)
                            .font(TendType.detail)
                            .foregroundStyle(.secondary)
                    }
                } else if let blocker, blocker != .base(.checking) {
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

    /// "What you'll see next": the provider dialogs a first start may
    /// show, each with its safe answer. Tend never answers them.
    private func firstRunGuide(_ steps: [TendFirstRun.Step]) -> some View {
        DisclosureGroup(isExpanded: $showsFirstRun) {
            VStack(alignment: .leading, spacing: TendSpace.xs) {
                Text("The first time the agent starts in a folder, its provider may ask these. Tend never answers them for you.")
                    .foregroundStyle(.secondary)
                ForEach(Array(steps.enumerated()), id: \.offset) { index, step in
                    Text(verbatim: "\(index + 1). \(TendFirstRun.line(step))")
                }
            }
            .font(TendType.detail)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.top, TendSpace.xs)
        } label: {
            // The words open it too, not only the small triangle: the
            // measured first run (C6-D) clicked them and nothing happened.
            Text("What you'll see next")
                .font(TendType.detail)
                .foregroundStyle(.secondary)
                .contentShape(Rectangle())
                .onTapGesture { withAnimation { showsFirstRun.toggle() } }
        }
    }

    /// "Use this checkout" / "Use a separate worktree", with one line on
    /// what each does here (Task contract, "Checkout choice").
    @ViewBuilder
    private var checkoutChoice: some View {
        VStack(alignment: .leading, spacing: TendSpace.s) {
            Text("Where to edit")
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
                // Keep each choice's accessibility name inside the group.
                .accessibilityElement(children: .contain)
                .accessibilityLabel(Text("Where to edit"))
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
                    Toggle("Use this checkout for both tasks", isOn: $confirmsSharedCheckout)
                        .toggleStyle(.checkbox)
                        .font(TendType.detail)
                        .disabled(!previewIsFresh)
                }
                if let steps = preview.firstRun, !steps.isEmpty, preview.blocked == nil {
                    firstRunGuide(steps)
                }
                if let blocked = preview.blocked {
                    HStack(alignment: .firstTextBaseline, spacing: TendSpace.s) {
                        Label(blocked.message, systemImage: "info.circle")
                            .font(TendType.detail)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                        if blocked.reason == "route" || blocked.reason == "fleet" {
                            Button("Use a team or route") { model.presentWorkStart() }
                                .buttonStyle(.link)
                                .font(TendType.detail)
                        }
                    }
                }
            } else if let previewFailure {
                HStack(alignment: .firstTextBaseline, spacing: TendSpace.s) {
                    Text(verbatim: previewFailure)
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
        let found: TendTaskStart.Preview?
        let failure: String?
        do {
            found = try await model.previewTask(TendTaskStart.Request(
                prompt: key.prompt, folder: key.folder, agent: selectedProgram,
                workID: resumingWorkID
            ))
            failure = nil
        } catch {
            found = nil
            failure = error.localizedDescription
        }
        // An answer for another folder, draft or checkout choice is dropped:
        // the look for the current one is on its way.
        guard !Task.isCancelled, key == previewKey, mode == checkout else { return }
        let sameFolder = previewedFor?.folder == key.folder
        preview = found
        previewedFor = found == nil ? nil : key
        previewFailure = failure
        previewIsFresh = found != nil
        // A new folder brings back its own remembered choice.
        if !sameFolder {
            checkout = TendTaskStart.rememberedCheckout(root: found?.source, in: launcher.defaults)
        }
    }

    private func blockerMessage(_ blocker: FleetStartBlocker) -> Text {
        switch blocker {
        case .base(.notConnected): Text("Available once tendd is connected.")
        case .base(.checking): Text("Checking tendd and your agent CLIs…")
        case .base(.noAgentCLI): Text("Install an agent CLI first.")
        case .base(.daemonTooOld): Text("The running tendd cannot start agents. Update Tend and restart tendd.")
        case .base(.missingFolder): Text("Choose a folder that exists on this Mac.")
        case .noTmux: Text("Install tmux first.")
        case .notSignedIn(let program): Text("Sign in to \(program.displayName) first.")
        case .trustPending(let program): Text("\(program.displayName) has not been allowed in this folder yet.")
        }
    }

    /// The fix for a blocker that needs one, shown above Start. Every fix
    /// keeps the draft; the box looks again by itself when Tend is back in
    /// front, and Check Again looks now.
    private func blockerFix(_ blocker: FleetStartBlocker) -> FleetStartBlockerFix? {
        switch blocker {
        case .base(.noAgentCLI):
            FleetStartBlockerFix(
                model: model,
                willOpenShell: { isPresented = false },
                title: "Install an agent CLI",
                detail: "Run one of these in a terminal, then come back. Tend finds it on its own.",
                commands: OnboardingChecklist.agentInstalls.map(\.command),
                checkAgain: { Task { await detectTools(force: true) } }
            )
        case .noTmux(let brew):
            FleetStartBlockerFix(
                model: model,
                willOpenShell: { isPresented = false },
                title: "Install tmux",
                detail: brew == nil
                    ? "A task runs its agent in tmux. Install Homebrew from brew.sh, then run this in a terminal and come back:"
                    : "A task runs its agent in tmux. Tend can install it with Homebrew now.",
                commands: brew == nil ? [OnboardingChecklist.tmuxInstall.command] : [],
                primary: brew.map { brew in
                    FleetStartBlockerFix.Action(
                        title: installingTmux ? "Installing tmux…" : "Install tmux",
                        busy: installingTmux
                    ) { installTmux(brew: brew) }
                },
                error: tmuxInstallError,
                explore: {
                    isPresented = false
                    model.select(.watch)
                },
                checkAgain: { Task { await detectTools(force: true) } }
            )
        case .notSignedIn(let program):
            FleetStartBlockerFix(
                model: model,
                willOpenShell: { isPresented = false },
                title: "Sign in to \(program.displayName)",
                detail: program == .codex
                    ? "Run this in a shell tab and finish signing in. Start becomes available as soon as it is done."
                    : "Run Claude once in a shell tab and sign in when it asks. Start becomes available as soon as it is done.",
                commands: FleetStartReadiness.signInCommand(program).map { [$0] } ?? [],
                checkAgain: { readinessRefresh += 1 }
            )
        case .trustPending(let program):
            FleetStartBlockerFix(
                model: model,
                willOpenShell: { isPresented = false },
                title: "Allow \(program.displayName) in this folder",
                detail: "\(program.displayName) asks once whether it may work in this folder. Run it here in a shell tab and answer yes, or answer it in the agent's tab after Start.",
                commands: FleetStartReadiness.trustCommand(program, folder: expandedFolder).map { [$0] } ?? [],
                secondary: FleetStartBlockerFix.Action(title: "Answer it in the agent's tab", busy: false) {
                    trustAnsweredInAgent.insert(expandedFolder)
                },
                checkAgain: { readinessRefresh += 1 }
            )
        case .base:
            nil
        }
    }

    private func seed() {
        promptFocused = true
        guard !seeded else { return }
        seeded = true
        launcher.error = nil
        guard folder.isEmpty else { return }
        launcher.taskDraftFolder = OnboardingFirstAgent.defaultFolder(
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
            launcher.taskDraftFolder = url.path
        }
    }

    /// Starts the task: one Work with one agent (`tend new`), in this
    /// checkout or its own worktree. Its row shows on Home and the agent's
    /// tab opens once its pane shows up.
    private func start() {
        guard canStart, startsTask, let program = selectedProgram else { return }
        let text = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        let key = previewKey
        let choice = effectiveCheckout
        let resuming = resumingWorkID
        let request = TendTaskStart.Request(
            prompt: text,
            folder: expandedFolder,
            agent: program,
            checkout: choice,
            sharedCheckout: confirmsSharedCheckout,
            bypassPermissions: unattendedPreference.wrappedValue,
            expectHead: resuming == nil ? taskPreview?.headCommit : nil,
            workID: resuming ?? taskPreview?.workID
        )
        // The yes was for this one start, and this look is used up.
        confirmsSharedCheckout = false
        previewIsFresh = false
        Task {
            guard let failure = await model.startTask(request) else {
                launcher.taskResume = nil
                launcher.homeTaskDraft = FleetStartTask.draftAfterStart(current: launcher.homeTaskDraft, submitted: text)
                isPresented = false
                return
            }
            if let saved = failure.savedWorkID {
                launcher.taskResume = FleetTaskResume(key: key, checkout: choice, workID: saved)
            }
            // Look again either way: Start needs a fresh preview.
            previewRefresh += 1
        }
    }
}

struct FleetExistingSessions: View {
    @ObservedObject var model: AppModel

    private var sessions: [FleetStartTask.Session] {
        FleetStartTask.existingSessions(in: model.executionSnapshot.watchHosts)
    }

    var body: some View {
        if !sessions.isEmpty {
            sessionsList
        }
    }

    private var sessionsList: some View {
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
}

/// What the box reads sign-in and trust for.
struct FleetStartReadinessKey: Hashable {
    let program: TendAgentProgram?
    let folder: String?
    let gitRoot: String?
    let refresh: Int
}

/// One blocker's fix above Start: what is missing, the one press or the
/// exact commands (Copy, Run in Shell), and Check Again.
struct FleetStartBlockerFix: View {
    struct Action {
        let title: LocalizedStringKey
        let busy: Bool
        let perform: () -> Void
    }

    @ObservedObject var model: AppModel
    let willOpenShell: () -> Void
    let title: LocalizedStringKey
    let detail: LocalizedStringKey
    var commands: [String] = []
    var primary: Action?
    var secondary: Action?
    var error: String?
    /// "Run a plain agent from Explore", for the tmux blocker.
    var explore: (() -> Void)?
    let checkAgain: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: TendSpace.s) {
            Label(title, systemImage: "exclamationmark.circle")
                .font(TendType.detail.weight(.semibold))
                .foregroundStyle(.orange)
            Text(detail)
                .font(TendType.detail)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            ForEach(commands, id: \.self) { command in
                OnboardingCommandLine(model: model, command: command, willOpenShell: willOpenShell)
            }
            if let error {
                Text(verbatim: error)
                    .font(TendType.mono)
                    .foregroundStyle(.red)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: TendSpace.s) {
                if let primary {
                    Button(action: primary.perform) {
                        HStack(spacing: TendSpace.xs) {
                            if primary.busy { ProgressView().controlSize(.small) }
                            Text(primary.title)
                        }
                    }
                    .buttonStyle(.tendPrimary)
                    .disabled(primary.busy)
                }
                if let secondary {
                    Button(secondary.title, action: secondary.perform)
                        .buttonStyle(.tendSecondary)
                        .disabled(secondary.busy)
                }
                Button("Check Again", action: checkAgain)
                    .buttonStyle(.tendSecondary)
                    .disabled(primary?.busy == true)
                if let explore {
                    Button("Run a plain agent from Explore", action: explore)
                        .buttonStyle(.link)
                        .font(TendType.detail)
                }
            }
            .controlSize(.small)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 10).fill(Color.orange.opacity(0.08)))
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Text(title))
    }
}
