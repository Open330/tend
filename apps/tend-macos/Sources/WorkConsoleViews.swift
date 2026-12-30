import AppKit
import SwiftUI

struct WorkStartView: View {
    @ObservedObject var model: AppModel
    @Binding var isPresented: Bool
    @Binding var taskBody: String
    let selectedFolder: Binding<String>?

    @State private var work = ""
    @State private var workspace = ""
    @State private var pipeline = ""
    @State private var external = ""
    @State private var skill = ""
    @State private var context = ""
    @State private var dryRun = false
    @State private var plannedRequest: TendWorkStartRequest?
    @State private var plannedConfigRevision: String?
    @State private var plannedRoute: String?
    @State private var planRefreshNotice: String?
    @State private var host = ""
    @AppStorage("nativeWorkDirectory") private var cwd = ""
    @State private var remoteFolder = ""
    /// The daemon keeps a Work queue (`work_queue_v1`).
    @State private var queueSupported = false
    /// Add to Queue and Start Work, one at a time.
    @StateObject private var submitter = WorkStartSubmitter()

    private var isLocalHost: Bool { model.isLocalHost(host) }

    private var options: TendWorkOptions? { model.workOptions(for: isLocalHost ? nil : host) }

    /// The folder field edits the persisted local default for the local host
    /// and a per-sheet path for a remote host, because remote paths mean
    /// nothing here and must not be remembered as the local default.
    private var folderBinding: Binding<String> {
        isLocalHost ? (selectedFolder ?? $cwd) : $remoteFolder
    }

    @State private var showsMore = false
    @State private var startedAt = Date()
    /// Random per form, kept from plan to launch, so two launches never
    /// share a made-up Work ID.
    @State private var idSuffix = WorkStartID.suffix()

    /// The Work ID the launch uses: the typed one, else one made from the
    /// task, so the task is all a person has to write.
    private var effectiveWork: String {
        let typed = work.trimmingCharacters(in: .whitespacesAndNewlines)
        return typed.isEmpty ? WorkStartID.make(task: taskBody, at: startedAt, suffix: idSuffix) : typed
    }

    private var matchedRoute: TendWorkOptions.Route? {
        options?.route(matching: TendWorkOptions.normalizedTaskID(effectiveWork), externalIssue: external)
    }

    /// The pipeline the launch would use: the explicit choice, else the
    /// matching route's pipeline.
    private var effectivePipeline: TendWorkOptions.Pipeline? {
        guard let options else { return nil }
        if pipeline.isEmpty { return matchedRoute?.pipeline.flatMap(options.pipeline(named:)) }
        return options.pipeline(named: pipeline)
    }

    private var localSessionNames: [String] {
        model.executionSnapshot.watchHosts
            .first(where: { isLocalHost ? $0.host.local : $0.host.alias == host })?
            .sessions
            .map(\.name)
            .filter { !$0.isEmpty } ?? []
    }

    private var workspaceSuggestions: [String] {
        var seen = Set<String>()
        var suggestions: [String] = []
        for candidate in [matchedRoute?.workspace].compactMap({ $0 }) + localSessionNames
        where seen.insert(candidate).inserted {
            suggestions.append(candidate)
        }
        return suggestions
    }

    /// Whether the launch directory is pinned by the route (cwd, worktree,
    /// or a prepare command) rather than by this form.
    private var routePinsDirectory: Bool {
        guard let route = matchedRoute else { return false }
        return route.worktree || route.prepare || (route.cwd?.isEmpty == false)
    }

    /// tendd runs `tend work up` from its own working directory, which for a
    /// GUI-launched daemon is `/`. Never let that become an agent's project
    /// folder: when neither the form nor the route names one, use home.
    private var effectiveDirectory: String? {
        let trimmed = folderBinding.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty { return trimmed }
        if routePinsDirectory { return nil }
        // A remote host's home is not known here; let the remote CLI use its
        // own cwd rules (the route, else the login directory).
        return isLocalHost ? FileManager.default.homeDirectoryForCurrentUser.path : nil
    }

    private var canSubmit: Bool {
        let hasTask = !taskBody.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let hasID = !work.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        guard hasTask || hasID, !model.isStartingWork, !submitter.isBusy else {
            return false
        }
        // With a loaded config the launch is predictable: refuse the combos
        // the CLI would refuse instead of surfacing its error afterwards.
        guard let options else { return true }
        if options.pipelines.isEmpty { return false }
        return effectivePipeline != nil
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(alignment: .top, spacing: 12) {
                VStack(alignment: .leading, spacing: 3) {
                    Text("Start task")
                        .font(TendType.page)
                }
                Spacer()
                if model.isLoadingWorkOptions {
                    ProgressView().controlSize(.small)
                }
            }
            .padding(20)

            Divider()

            Form {
                Section("Task options") {
                    Toggle("Use a team or route", isOn: $model.workStartUsesTeam)
                        .disabled(model.isStartingWork || submitter.isBusy)
                }
                Section("Task request") {
                    TextEditor(text: $taskBody)
                        .accessibilityLabel("Task request")
                        .font(TendType.body)
                        .frame(minHeight: 120)
                        .overlay(alignment: .topLeading) {
                            if taskBody.isEmpty {
                                Text("What needs to get done? For example: fix the login timeout on slow networks and add a test.")
                                    .foregroundStyle(.secondary)
                                    .padding(.top, 7)
                                    .padding(.leading, 5)
                                    .allowsHitTesting(false)
                            }
                        }
                }

                Section("Where") {
                    hostPicker
                    HStack {
                        TextField(
                            isLocalHost ? "Project folder" : "Project folder on \(host)",
                            text: folderBinding
                        )
                        if isLocalHost {
                            Button("Choose…", action: chooseDirectory)
                        }
                    }
                    if folderBinding.wrappedValue.trimmingCharacters(in: .whitespaces).isEmpty, options != nil, !routePinsDirectory {
                        Text(isLocalHost
                            ? "Defaults to your home folder; choose the project the agents should work in."
                            : "Type the project path on \(host).")
                            .font(TendType.detail)
                            .foregroundStyle(.orange)
                    }
                }

                Section("Team") {
                    pipelineSection
                    Text("New pipeline agents can run commands and edit files without approval prompts. Check the agents and checkout before launching.")
                        .font(TendType.detail)
                        .foregroundStyle(.secondary)
                    MacUsageGuideButton(title: "Team planning help", topic: "team")
                        .buttonStyle(.link)
                }

                if let plan = model.workStartPlan {
                    Section("Plan") {
                        if plannedRequest == startRequest(dryRun: true) {
                            WorkPlanView(
                                result: plan,
                                host: isLocalHost ? nil : host,
                                allowsLaunch: plannedConfigRevision != nil && plan.planDirectoryRevision != nil
                            ) {
                                submit(launchingPlan: true)
                            }
                            .disabled(submitter.isBusy || model.isStartingWork)
                        } else {
                            Text("The task inputs changed. Build a new plan before launching from the preview.")
                                .foregroundStyle(.secondary)
                        }
                    }
                }

                Section {
                    DisclosureGroup("More options", isExpanded: $showsMore) {
                        TextField("Task ID", text: $work, prompt: Text(WorkStartID.make(task: taskBody, at: startedAt, suffix: idSuffix)))
                        TextField("External issue, for example ENG-1234 (optional)", text: $external)
                        routeSummary
                        if !external.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                            Text("A matching ticket lookup can call a billed provider using the host’s ticket permissions, even in Plan only. Leave External issue blank to skip lookup.")
                                .font(TendType.detail)
                                .foregroundStyle(.secondary)
                        }
                        HStack {
                            TextField("Project (optional)", text: $workspace)
                            if !workspaceSuggestions.isEmpty {
                                Menu {
                                    ForEach(workspaceSuggestions, id: \.self) { suggestion in
                                        Button(suggestion) { workspace = suggestion }
                                    }
                                } label: {
                                    Image(systemName: "chevron.up.chevron.down")
                                }
                                .menuStyle(.borderlessButton)
                                .fixedSize()
                                .help("Use the route's project or an existing session")
                            }
                        }
                        skillField
                        TextField("Additional context (optional)", text: $context)
                        Toggle("Plan only — do not create agents", isOn: $dryRun)
                        if dryRun && matchedRoute?.worktree == true {
                            Text("Building this plan may create the route’s Git worktree. It does not start agents.")
                                .font(TendType.detail)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
            }
            .formStyle(.grouped)

            if let planRefreshNotice {
                Text(planRefreshNotice)
                    .font(TendType.detail)
                    .foregroundStyle(.orange)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 16)
            }
            if let error = model.workStartError {
                VStack(alignment: .leading, spacing: 8) {
                    Label(error, systemImage: "exclamationmark.triangle.fill")
                        .font(TendType.detail)
                        .foregroundStyle(.red)
                        .textSelection(.enabled)
                    if model.needsWorkConfiguration {
                        HStack {
                            Text("No Work routing is configured yet. Install a preset above, or let an agent write the config in an interactive Shell tab.")
                                .font(TendType.detail)
                                .foregroundStyle(.secondary)
                            Spacer()
                            Button("Configure Work…", action: configureWork)
                                .buttonStyle(.tendPrimary)
                        }
                    }
                }
                .padding(.horizontal, 20)
                .padding(.bottom, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
            } else if let status = model.workStartStatus {
                HStack(spacing: 8) {
                    if model.isStartingWork { ProgressView().controlSize(.small) }
                    Text(status)
                        .font(TendType.detail)
                        .foregroundStyle(.secondary)
                }
                .padding(.horizontal, 20)
                .padding(.bottom, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
            }

            if let queueError = submitter.queueError {
                Label(queueError, systemImage: "exclamationmark.triangle.fill")
                    .font(TendType.detail)
                    .foregroundStyle(.red)
                    .textSelection(.enabled)
                    .padding(.horizontal, 20)
                    .padding(.bottom, 8)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }

            Divider()

            HStack {
                Spacer()
                Button("Cancel") { isPresented = false }
                    .disabled(model.isStartingWork || submitter.isBusy)
                if queueSupported {
                    Button("Schedule start") { addToQueue() }
                        .buttonStyle(.tendSecondary)
                        .disabled(!canQueue)
                        .help(queueHelp)
                }
                Button(dryRun ? "Build Plan" : "Start") { submit() }
                    .buttonStyle(.tendPrimary)
                    .disabled(!canSubmit)
                    .keyboardShortcut(.defaultAction)
            }
            .padding(16)
        }
        .frame(width: 620, height: 640)
        .interactiveDismissDisabled(submitter.isBusy)
        .task {
            let client = model.client
            queueSupported = await client.supports(tendWorkQueueCapability)
        }
        // Templates open over this sheet, so the form above is kept.
        .sheet(isPresented: $model.isPresentingTemplates) {
            WorkTemplatesSheet(model: model)
        }
        .onChange(of: model.workStartTemplateChoice) { choice in
            // A template's Start button chose it in the template manager;
            // each choice is its own event, so choosing the same one again
            // still applies.
            if let choice { pipeline = choice.pipeline ?? "" }
        }
        .onAppear {
            pipeline = model.workStartPreselectedPipeline ?? ""
            if let preselectedHost = model.workStartPreselectedHost, !model.isLocalHost(preselectedHost) {
                host = preselectedHost
            }
        }
        .onChange(of: model.workOptions) { updated in
            // A preset installed from this sheet becomes the selection; a
            // previously chosen pipeline that vanished from the config
            // returns to the route default.
            guard let updated else { return }
            if !pipeline.isEmpty, updated.pipeline(named: pipeline) == nil {
                pipeline = ""
            }
        }
    }

    @ViewBuilder
    private var hostPicker: some View {
        let hosts = model.workCapableHosts
        if hosts.count > 1 {
            Picker("Host", selection: Binding(get: { host }, set: { selected in
                guard selected != host else { return }
                host = selected
                pipeline = ""
                workspace = ""
                Task { await model.loadWorkOptions(host: model.isLocalHost(selected) ? nil : selected) }
            })) {
                ForEach(hosts) { candidate in
                    Group {
                        if candidate.local {
                            Text("\(candidate.alias) (this Mac)")
                        } else {
                            Text(candidate.alias)
                        }
                    }
                    .tag(candidate.local ? "" : candidate.alias)
                }
            }
            if !isLocalHost, !model.supportsHostWorkCommands {
                Label(
                    "Starting Work on \(host) needs the updated tendd on this Mac (Use Bundled tendd), and tend on \(host) must know `work options`.",
                    systemImage: "exclamationmark.triangle"
                )
                .font(TendType.detail)
                .foregroundStyle(.orange)
            } else if !isLocalHost {
                Text("The pipeline and route come from \(host)'s config; agents start in tmux on that host.")
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder
    private var routeSummary: some View {
        if let options, ![taskBody, work, external].allSatisfy({
            $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        }) {
            if let route = matchedRoute {
                Label {
                    Text(routeDescription(route))
                        .font(TendType.detail)
                        .foregroundStyle(.secondary)
                } icon: {
                    Image(systemName: "arrow.triangle.branch")
                        .foregroundStyle(.tint)
                }
            } else if options.pipelines.isEmpty {
                EmptyView()
            } else {
                Label("No route matches these inputs. Choose a pipeline in Team.", systemImage: "arrow.triangle.branch")
                    .font(TendType.detail)
                    .foregroundStyle(.orange)
            }
        }
    }

    private func routeDescription(_ route: TendWorkOptions.Route) -> String {
        var parts = [String(localized: "Route \(route.match)")]
        if let name = route.pipeline, !name.isEmpty {
            parts.append(String(localized: "pipeline \(name)"))
        }
        if let workspace = route.workspace, !workspace.isEmpty {
            parts.append(String(localized: "project \(workspace)"))
        }
        if route.worktree {
            parts.append(String(localized: "own git worktree"))
        } else if let cwd = route.cwd, !cwd.isEmpty {
            parts.append(String(localized: "cwd \(cwd)"))
        }
        return parts.joined(separator: " → ")
    }

    @ViewBuilder
    private var pipelineSection: some View {
        if let options {
            if options.pipelines.isEmpty {
                WorkPresetGallery(
                    options: options,
                    host: isLocalHost ? nil : host,
                    model: model,
                    onInstalled: { installed in pipeline = installed },
                    onDescribe: describeWithAgent
                )
            } else {
                HStack {
                    Picker("Pipeline", selection: $pipeline) {
                        Text(defaultPipelineLabel).tag("")
                        ForEach(options.pipelines) { candidate in
                            Text(candidate.name).tag(candidate.name)
                        }
                    }
                    Button("Manage Templates…") { model.presentTemplates() }
                        .help("Edit pipelines and the routes that pick them")
                }
                if let selected = effectivePipeline {
                    VStack(alignment: .leading, spacing: 8) {
                        if let description = selected.description, !description.isEmpty {
                            Text(description)
                                .font(TendType.detail)
                                .foregroundStyle(.secondary)
                        }
                        PipelineStagesView(agents: selected.agents)
                        if let layout = selected.layout, !layout.isEmpty {
                            Text("tmux layout \(layout)")
                                .font(TendType.monoSmall)
                                .foregroundStyle(.secondary)
                        }
                    }
                } else if pipeline.isEmpty {
                    Text("The route for this Work id names no pipeline. Pick one to launch.")
                        .font(TendType.detail)
                        .foregroundStyle(.orange)
                }
            }
        } else if let error = model.workOptionsError(for: isLocalHost ? nil : host) {
            TextField("Pipeline (use configured route when empty)", text: $pipeline)
            Label(error, systemImage: "exclamationmark.triangle.fill")
                .font(TendType.detail)
                .foregroundStyle(.orange)
                .textSelection(.enabled)
        } else {
            TextField("Pipeline (use configured route when empty)", text: $pipeline)
            Group {
                if isLocalHost {
                    Text("Reading pipelines from the tend config…")
                } else {
                    Text("Reading pipelines from \(host)…")
                }
            }
            .font(TendType.detail)
            .foregroundStyle(.secondary)
        }
    }

    /// `tend work init` runs in a local Shell tab, so it is offered for the
    /// local host only.
    private var describeWithAgent: (() -> Void)? {
        guard isLocalHost else { return nil }
        return { configureWork() }
    }

    private var defaultPipelineLabel: String {
        if let name = matchedRoute?.pipeline, !name.isEmpty {
            return String(localized: "Route default (\(name))")
        }
        return work.trimmingCharacters(in: .whitespaces).isEmpty
            ? String(localized: "Route default")
            : String(localized: "Route default (none)")
    }

    @ViewBuilder
    private var skillField: some View {
        if let skills = options?.skills, !skills.isEmpty {
            Picker("Message skill", selection: $skill) {
                Text("None").tag("")
                ForEach(skills) { candidate in
                    Text(verbatim: candidate.summary.map { "\(candidate.name) — \($0)" } ?? candidate.name)
                        .tag(candidate.name)
                }
            }
        } else {
            TextField("Message skill (optional)", text: $skill)
        }
    }

    /// The form as Add to Queue reads it.
    private var queueForm: WorkQueueForm {
        WorkQueueForm(
            prompt: taskBody,
            work: work,
            routeKey: effectiveWork,
            workspace: workspace,
            pipeline: pipeline,
            folder: folderBinding.wrappedValue,
            external: external,
            skill: skill,
            context: context
        )
    }

    /// Queueing starts a new Work on this Mac only, and never as a plan.
    private var canQueue: Bool {
        guard isLocalHost, !dryRun, canSubmit else { return false }
        if case .ready = queueForm.plan(options: options) { return true }
        return false
    }

    private var queueHelp: String {
        if !isLocalHost { return String(localized: "Only this Mac's tendd keeps a queue") }
        if dryRun { return String(localized: "A plan is not queued; turn off Plan only") }
        switch queueForm.plan(options: options) {
        case .noFolder:
            return String(localized: "Choose a folder, or a Work ID whose route provides one and names a workspace")
        case .relativeFolder:
            return String(localized: "Choose an absolute folder to queue this Work")
        case .noPrompt:
            return String(localized: "Write the task to queue it")
        case .ready:
            return String(localized: "tendd starts this Work when the queue's turn and a free slot come")
        }
    }

    private func addToQueue() {
        guard canQueue, case .ready(let draft) = queueForm.plan(options: options) else { return }
        let client = model.client
        let model = model
        let submitted = taskBody.trimmingCharacters(in: .whitespacesAndNewlines)
        let typedWork = work.trimmingCharacters(in: .whitespacesAndNewlines)
        let line = taskBody.split(whereSeparator: \.isNewline).first.map(String.init) ?? ""
        Task {
            let queued = await submitter.queue(draft, busy: model.isStartingWork) { request in
                try await client.makeWorkQueueClient().add(request)
            }
            guard queued else { return }
            taskBody = FleetStartTask.draftAfterStart(current: taskBody, submitted: submitted)
            isPresented = false
            model.reportAgentActionDone(String(localized: "Scheduled to start: \(typedWork.isEmpty ? line : typedWork)"))
            NotificationCenter.default.post(name: .tendWorkQueued, object: nil)
        }
    }

    private func startRequest(
        dryRun: Bool, planConfigRevision: String? = nil, planDirectoryRevision: String? = nil,
        planRoute: String? = nil
    ) -> TendWorkStartRequest {
        TendWorkStartRequest(
            work: effectiveWork,
            workspace: workspace,
            pipeline: pipeline,
            cwd: effectiveDirectory,
            external: external,
            skill: skill,
            body: taskBody,
            context: context,
            dryRun: dryRun,
            planConfigRevision: planConfigRevision,
            planDirectoryRevision: planDirectoryRevision,
            planRoute: planRoute,
            host: isLocalHost ? nil : host
        )
    }

    private func submit(launchingPlan: Bool = false) {
        guard canSubmit else { return }
        let previewRequest = startRequest(dryRun: true)
        let directoryRevision = launchingPlan ? model.workStartPlan?.planDirectoryRevision : nil
        guard !launchingPlan || (plannedRequest == previewRequest && plannedConfigRevision != nil && directoryRevision != nil)
        else { return }
        let buildsPlan = dryRun && !launchingPlan
        let previousRevision = plannedConfigRevision
        let displayedRevision = options?.planConfigRevision
        let displayedRoute = matchedRoute?.match ?? ""
        let previousRoute = plannedRoute
        Task {
            let started = await submitter.start(busy: model.isStartingWork) {
                var revision = launchingPlan ? previousRevision : nil
                if buildsPlan, await model.client.supports(TendIPCClient.workPlanConfigRevisionCapability) {
                    guard let fresh = await model.loadWorkOptions(host: previewRequest.host) else {
                        planRefreshNotice = String(localized: "Could not refresh the host’s Work options. Check its connection and try again.")
                        return false
                    }
                    guard fresh.planConfigRevision == displayedRevision else {
                        planRefreshNotice = String(localized: "The host’s Work options changed. Review the route and choose Build Plan again.")
                        plannedRequest = nil
                        return false
                    }
                    revision = fresh.planConfigRevision
                }
                guard previewRequest == startRequest(dryRun: true) else { return false }
                planRefreshNotice = nil
                plannedRequest = buildsPlan ? previewRequest : nil
                plannedConfigRevision = buildsPlan ? revision : nil
                let route: String? = if launchingPlan {
                    previousRoute
                } else if buildsPlan && revision != nil {
                    displayedRoute
                } else {
                    nil
                }
                plannedRoute = buildsPlan ? route : nil
                let request = startRequest(
                    dryRun: buildsPlan, planConfigRevision: revision, planDirectoryRevision: directoryRevision,
                    planRoute: route
                )
                return await model.startWork(request)
            }
            if started {
                taskBody = FleetStartTask.draftAfterStart(
                    current: taskBody, submitted: (previewRequest.body ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                )
                isPresented = false
            }
        }
    }

    private func chooseDirectory() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        let folder = folderBinding.wrappedValue
        panel.directoryURL = folder.isEmpty
            ? FileManager.default.homeDirectoryForCurrentUser
            : URL(fileURLWithPath: folder, isDirectory: true)
        if panel.runModal() == .OK, let url = panel.url {
            folderBinding.wrappedValue = url.path
            if workspace.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                workspace = url.lastPathComponent
            }
        }
    }

    private func configureWork() {
        Task {
            if await model.configureWork(cwd: folderBinding.wrappedValue) {
                isPresented = false
            }
        }
    }
}

struct NativeWatchView: View {
    @ObservedObject var model: AppModel
    @Environment(\.colorScheme) private var colorScheme

    private var selectedPane: TendWatchPane? {
        model.watchSelection.flatMap { model.executionSnapshot.watchPane(id: $0) }
    }

    var body: some View {
        Group {
            if let selectedPane {
                FleetPaneWorkspace(pane: selectedPane, model: model)
                    .id(selectedPane.id)
            } else {
                ConsoleUnavailableView(
                    title: "No pane selected",
                    systemImage: "sidebar.left",
                    description: "Choose a session, window, or pane in Explorer. Tend will resolve it to a live pane."
                )
            }
        }
        .background(TendSurfacePalette.workspace(for: colorScheme))
    }
}

private struct FleetPaneWorkspace: View {
    private enum PaneModule: CaseIterable, Identifiable {
        case overview
        case collaborate
        case changes // WS-D

        var id: Self { self }

        var title: LocalizedStringKey {
            switch self {
            case .overview: "Overview"
            case .collaborate: "Collaborate"
            case .changes: "Changes" // WS-D
            }
        }
    }

    let pane: TendWatchPane
    @ObservedObject var model: AppModel
    @State private var attachedSessionID: String?
    @State private var stoppingPanelSession = false
    /// The in-flight panel attach, so closing the panel can cancel it.
    @State private var attachTask: Task<Void, Never>?
    /// The handoff's attach failed: the bar says so and offers Try Again
    /// instead of leaving a read-only pane under it.
    @State private var handoffAttachFailed = false
    @State private var module: PaneModule = .overview
    @ObservedObject private var reviewDrafts = ReviewDraftStore.shared // WS-D: Changes tab badge
    @StateObject private var questions = FleetScreenQuestions()
    /// The preview's screen: a permission is answered only as shown there.
    @State private var shown: FleetShownScreen?

    var body: some View {
        VStack(spacing: 0) {
            paneHeader
            Divider()
            VSplitView {
                Group {
                    switch module {
                    case .overview:
                        FleetPaneInspector(
                            pane: pane,
                            model: model,
                            compact: false,
                            openInShell: { openInShell() },
                            screenLine: questions.line(for: pane.hosted),
                            terminalScreen: attachedSessionID == nil && shown?.pane == pane.id ? shown?.screen : nil,
                            onRead: { questions.note($0, for: $1) }
                        )
                    case .collaborate:
                        TendCollaborationView(
                            pane: pane,
                            client: model.client,
                            mailboxRevision: model.mailboxRevisions[pane.host.alias]
                        )
                    case .changes: // WS-D
                        ChangesWorkspaceView(pane: pane, model: model)
                    }
                }
                .frame(minHeight: 180)

                VStack(spacing: 0) {
                    if model.dialogHandoffPane == pane.id {
                        dialogHandoffBar
                    }
                    WatchLivePanePanel(
                        pane: pane,
                        model: model,
                        attachedSessionID: attachedSessionID,
                        startAttach: attachInPanel,
                        stopAttach: stopPanelAttach,
                        sessionExited: panelSessionExited,
                        screenLine: questions.line(for: pane.hosted),
                        screenUnread: questions.isUnread(pane.hosted),
                        onScreen: pane.agent.map(FleetScreenQuestion.waits) == true
                            ? { [id = pane.id] in shown = FleetShownScreen(pane: id, screen: $0) } : nil
                    )
                }
                .frame(minHeight: 200, idealHeight: 360)
            }
        }
        .task(id: pane.hosted.map(FleetScreenQuestion.key)) {
            guard let hosted = pane.hosted, FleetScreenQuestion.waits(hosted.agent) else { return }
            await questions.watch([hosted], all: true, client: model.client)
        }
        // A provider-dialog handoff (C9-B) lands here typing: the pane is
        // attached at once, and the terminal takes the keyboard.
        // Waits for the one attach slot when another attach is in flight;
        // a failed attach stays failed until Try Again on the bar.
        .task(id: "\(model.dialogHandoffPane.map { "\($0)" } ?? "")|\(opensTyping)|\(model.isAttachingPane)|\(handoffAttachFailed)") {
            if model.dialogHandoffPane != pane.id { handoffAttachFailed = false }
            if TendDialogHandoff.shouldAttach(
                handoffPane: model.dialogHandoffPane, pane: pane.id, attached: attachedSessionID != nil,
                inFlight: attachTask != nil, slotBusy: model.isAttachingPane, failed: handoffAttachFailed
            ) {
                attachInPanel()
            } else if opensTyping, TendDialogHandoff.shouldAttach(
                handoffPane: model.typingPane, pane: pane.id, attached: attachedSessionID != nil,
                inFlight: attachTask != nil, slotBusy: model.isAttachingPane, failed: false
            ) {
                // Once: a failed attach shows its error and is not retried.
                model.typingPane = nil
                attachInPanel()
            } else if opensTyping, attachedSessionID != nil {
                model.typingPane = nil
            }
        }
        .onDisappear(perform: stopPanelAttach)
        // WS-D: ⌃⇧G Show Changes
        .onReceive(NotificationCenter.default.publisher(for: .tendShowChanges)) { note in
            if ChangesShowRequest.matches(note.object, pane: pane, watchSelection: model.watchSelection) {
                module = .changes
            }
        }
    }

    /// A breadcrumb bar, like an editor's path above the file: the inspector
    /// below already titles the pane, so this row only locates it and
    /// switches the module.
    private var paneHeader: some View {
        HStack(spacing: 8) {
            HostIdentityBadge(identity: pane.host, size: 14)
            breadcrumbs
                .layoutPriority(-1)
            Spacer(minLength: 8)
            TendPaneUsageAccessory(agent: pane.agent, target: TendAgentActionTarget(pane)) // WS-C usage
            if let target = TendAgentActionTarget(pane) {
                TendAgentActionBar(model: model, target: target)
            }
            // WS-D: the Changes tab carries the pending review comment count.
            TendTextTabs(items: PaneModule.allCases.filter { $0 != .collaborate || module == .collaborate }, selection: $module) {
                $0 == .changes ? ChangesTab.title(for: pane, drafts: reviewDrafts) : $0.title
            }
            if module != .collaborate {
                Button { module = .collaborate } label: {
                    Label("Collaborate", systemImage: "person.2")
                }
                .buttonStyle(.tendIcon)
                .help("Collaborate")
            }
            Button {
                Task { await model.refresh() }
            } label: {
                Label("Refresh", systemImage: "arrow.clockwise")
            }
            .buttonStyle(.tendIcon)
            .help("Refresh")
        }
        .padding(.leading, 12)
        .padding(.trailing, 8)
        .frame(height: TendTheme.breadcrumbHeight)
    }

    private var breadcrumbs: some View {
        let parts = [pane.host.alias, pane.pane.session, pane.pane.windowName, pane.pane.paneID]
            .filter { !$0.isEmpty }
        return HStack(spacing: 4) {
            ForEach(Array(parts.enumerated()), id: \.offset) { index, part in
                if index > 0 {
                    Image(systemName: "chevron.right")
                        .font(TendType.glyph)
                        .foregroundStyle(.tertiary)
                }
                Text(verbatim: part)
                    .foregroundStyle(index == parts.count - 1 ? Color.primary : Color.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
        }
        .font(TendType.detail)
    }

    /// Says where the handoff goes next, and lets the person stay.
    private var dialogHandoffBar: some View {
        HStack(spacing: 8) {
            Image(systemName: "arrow.uturn.backward.circle")
                .foregroundStyle(.orange)
            if handoffAttachFailed {
                Text("Could not attach the agent's terminal. \(model.attachError ?? "")")
                    .font(TendType.detail)
                    .foregroundStyle(.red)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Button("Try Again") {
                    handoffAttachFailed = false
                }
                .buttonStyle(.tendSecondary)
                .controlSize(.small)
                .disabled(model.isAttachingPane || attachTask != nil)
            } else {
                Text("Answer the dialog below. Tend takes you back to the task when it is answered.")
                    .font(TendType.detail)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            Button("Stay Here") { model.cancelDialogHandoff() }
                .buttonStyle(.tendGhost)
                .controlSize(.small)
                .help("Keep this tab open after the dialog is answered")
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(Color.orange.opacity(0.08))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tend.dialogHandoff.bar")
    }

    /// The person chose to answer this pane's agent and its own tab is in
    /// front. Watch or another window showing the same pane leaves it alone.
    private var opensTyping: Bool {
        model.typingPane == pane.id && model.sidebarSelection == .pane(pane.id)
    }

    private func attachInPanel() {
        guard attachedSessionID == nil, attachTask == nil, !model.isAttachingPane else { return }
        let model = model
        attachTask = Task {
            let session = await model.attach(pane: pane, selectShell: false)
            // The panel closed mid-attach: `stopPanelAttach` had no session
            // id to end yet, so the one tendd just created is ours to end.
            if Task.isCancelled {
                if let session { Self.terminatePanelSession(session.id, model: model) }
                return
            }
            attachTask = nil
            guard let session else {
                if model.dialogHandoffPane == pane.id { handoffAttachFailed = true }
                return
            }
            handoffAttachFailed = false
            attachedSessionID = session.id
        }
    }

    private func openInShell() {
        if let sessionID = attachedSessionID {
            attachedSessionID = nil
            model.select(.shell(sessionID))
            return
        }
        Task { await model.attach(pane: pane) }
    }

    private func stopPanelAttach() {
        attachTask?.cancel()
        attachTask = nil
        guard let sessionID = attachedSessionID, !stoppingPanelSession else { return }
        stoppingPanelSession = true
        Task {
            defer { stoppingPanelSession = false }
            do {
                try await model.client.terminateSession(id: sessionID)
                if attachedSessionID == sessionID { attachedSessionID = nil }
            } catch {
                model.reportAgentActionError(String(localized: "Could not detach Live Pane: \(error.localizedDescription)"))
            }
            await model.refresh()
        }
    }

    private static func terminatePanelSession(_ sessionID: String, model: AppModel) {
        Task {
            do {
                try await model.client.terminateSession(id: sessionID)
            } catch {
                TendLog.app.error(
                    "ending Live Pane session \(sessionID, privacy: .public) failed: \(error.localizedDescription, privacy: .public)"
                )
            }
            await model.refresh()
        }
    }

    private func panelSessionExited() {
        attachedSessionID = nil
        Task { await model.refresh() }
    }
}

struct HostRegistrationView: View {
    @ObservedObject var model: AppModel
    @Environment(\.dismiss) private var dismiss
    @State private var alias = ""
    @State private var ssh = ""
    @State private var mode = "observe"
    @State private var connect = "auto"
    @State private var tendPath = "tend"
    @State private var remoteSocket = ""
    @State private var overwrite = false

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                VStack(alignment: .leading, spacing: 3) {
                    Text("Register Host")
                        .font(TendType.cardTitle)
                    Text("Add an OpenSSH target to Tend's central host inventory.")
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button("Cancel") {
                    model.isPresentingHostRegistration = false
                    dismiss()
                }
                    .keyboardShortcut(.cancelAction)
                Button("Register") { register() }
                    .keyboardShortcut(.defaultAction)
                    .buttonStyle(.tendPrimary)
                    .disabled(model.isRegisteringHost || alias.trimmingCharacters(in: .whitespaces).isEmpty || ssh.trimmingCharacters(in: .whitespaces).isEmpty)
            }
            .padding(20)

            Divider()

            Form {
                Section("Identity") {
                    TextField("Alias", text: $alias, prompt: Text(verbatim: "build-mac"))
                    TextField("SSH target", text: $ssh, prompt: Text("user@host or ~/.ssh/config alias"))
                    Picker("Access", selection: $mode) {
                        Text("Observe only").tag("observe")
                        Text("Control").tag("control")
                    }
                    Picker("Connect", selection: $connect) {
                        Text("Automatically").tag("auto")
                        Text("On demand").tag("on-demand")
                    }
                }

                Section("Remote runtime") {
                    TextField("tend executable", text: $tendPath)
                    TextField("Remote socket (optional)", text: $remoteSocket)
                }

                Section {
                    Toggle("Replace an existing host with this alias", isOn: $overwrite)
                    Text("Observe is the safe default. Control permits prompts, attach, and collaboration operations on the remote host.")
                        .font(TendType.detail)
                        .foregroundStyle(.secondary)
                }

                if let error = model.hostRegistrationError {
                    Section("Registration failed") {
                        Text(error)
                            .foregroundStyle(.red)
                            .textSelection(.enabled)
                    }
                }
            }
            .formStyle(.grouped)

            if model.isRegisteringHost {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("Saving inventory and reloading tendd…")
                        .font(TendType.detail)
                        .foregroundStyle(.secondary)
                }
                .padding(.bottom, 14)
            }
        }
        .frame(width: 560, height: 540)
    }

    private func register() {
        Task {
            let registered = await model.registerHost(
                TendHostRegistrationRequest(
                    alias: alias,
                    ssh: ssh,
                    mode: mode,
                    connect: connect,
                    tendPath: tendPath,
                    remoteSocket: remoteSocket,
                    overwrite: overwrite
                )
            )
            if registered { dismiss() }
        }
    }
}

struct FleetPaneModuleView: View {
    let pane: TendWatchPane
    @ObservedObject var model: AppModel

    var body: some View {
        FleetPaneWorkspace(pane: pane, model: model)
    }
}

struct PromptFeedback: Equatable {
    let message: String
    let succeeded: Bool
}

enum PromptComposerRules {
    static func canSend(prompt: String, sending: Bool, hosts: [TendFleetHostIdentity]) -> Bool {
        !prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && !sending && !hosts.isEmpty
            && hosts.allSatisfy { $0.local || $0.mode == "control" }
    }

    static func shouldClearDraft(current: String, submitted: String, revision: UUID, submittedRevision: UUID) -> Bool {
        current == submitted && revision == submittedRevision
    }

    static func handlesSendKey(keyCode: UInt16, modifiers: NSEvent.ModifierFlags, focused: Bool, markedText: Bool) -> Bool {
        focused && !markedText && keyCode == 36
            && modifiers.intersection(.deviceIndependentFlagsMask).subtracting([.capsLock, .numericPad]) == .command
    }
}

struct PromptComposerStatus: View {
    let feedback: PromptFeedback?
    @State private var showsDetails = false

    var body: some View {
        Color.clear
            .frame(width: 132, height: 24)
            .overlay(alignment: .trailing) {
                if let feedback {
                    Button {
                        showsDetails.toggle()
                    } label: {
                        Label(feedback.message, systemImage: feedback.succeeded ? "checkmark.circle" : "exclamationmark.circle")
                            .font(TendType.meta)
                            .lineLimit(1)
                            .truncationMode(.tail)
                            .foregroundStyle(feedback.succeeded ? Color.green : Color.red)
                            .frame(maxWidth: .infinity, alignment: .trailing)
                    }
                    .buttonStyle(.plain)
                    .help(Text(verbatim: feedback.message))
                    .accessibilityLabel(Text(verbatim: feedback.message))
                    .accessibilityHint("Show prompt status details")
                    .popover(isPresented: $showsDetails) {
                        ScrollView {
                            Text(verbatim: feedback.message)
                                .font(TendType.detail)
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(12)
                        }
                        .frame(width: 360, height: 180)
                    }
                }
            }
            .onChange(of: feedback) { _ in showsDetails = false }
    }
}

private struct PromptComposerSendKey: NSViewRepresentable {
    let focused: Bool
    let send: () -> Void

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        context.coordinator.update(view: view, focused: focused, send: send)
        context.coordinator.monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak coordinator = context.coordinator] event in
            guard let coordinator,
                  let window = coordinator.view?.window,
                  window.isKeyWindow, event.window === window,
                  let editor = window.firstResponder as? NSTextView,
                  PromptComposerRules.handlesSendKey(
                    keyCode: event.keyCode, modifiers: event.modifierFlags,
                    focused: coordinator.focused, markedText: editor.hasMarkedText()
                  ) else { return event }
            coordinator.send()
            return nil
        }
        return view
    }

    func updateNSView(_ view: NSView, context: Context) {
        context.coordinator.update(view: view, focused: focused, send: send)
    }

    static func dismantleNSView(_ view: NSView, coordinator: Coordinator) {
        if let monitor = coordinator.monitor { NSEvent.removeMonitor(monitor) }
        coordinator.monitor = nil
    }

    final class Coordinator {
        weak var view: NSView?
        var focused = false
        var send: () -> Void = {}
        var monitor: Any?

        func update(view: NSView, focused: Bool, send: @escaping () -> Void) {
            self.view = view
            self.focused = focused
            self.send = send
        }
    }
}

struct PanePromptComposer: View {
    let host: TendFleetHostIdentity
    let pane: TendPaneInfo
    let client: TendIPCClient
    /// Who the words go to; nil for a pane without an agent.
    let agentName: String?
    @Binding var prompt: String
    @Binding var sending: Bool
    @Binding var feedback: PromptFeedback?
    @State private var draftRevision = UUID()
    @FocusState private var promptFocused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    promptField
                    sendControls.fixedSize()
                }
                VStack(alignment: .trailing, spacing: 8) {
                    promptField
                    sendControls
                }
            }
            if !host.local && host.mode != "control" {
                Text("This host is registered in observe mode. Change it to control to send prompts.")
                    .font(TendType.meta)
                    .foregroundStyle(.orange)
            }
        }
        .background(PromptComposerSendKey(focused: promptFocused, send: send))
    }

    private var promptField: some View {
        TextField(agentName.map { String(localized: "Message \($0)…") } ?? String(localized: "Send a prompt to this pane"), text: Binding(
            get: { prompt },
            set: { prompt = $0; draftRevision = UUID() }
        ), axis: .vertical)
            .lineLimit(1...4)
            .focused($promptFocused)
            .tendFieldChrome(focused: promptFocused)
            .onSubmit(send)
    }

    private var sendControls: some View {
        HStack(spacing: 8) {
            PromptComposerStatus(feedback: feedback)
            sendButton
        }
    }

    private var sendButton: some View {
        Button("Send", action: send)
            .buttonStyle(.tendPrimary)
            .disabled(!PromptComposerRules.canSend(prompt: prompt, sending: sending, hosts: [host]))
    }

    private func send() {
        guard PromptComposerRules.canSend(prompt: prompt, sending: sending, hosts: [host]) else { return }
        let submitted = prompt
        let submittedRevision = draftRevision
        let text = submitted.trimmingCharacters(in: .whitespacesAndNewlines)
        sending = true
        feedback = nil
        Task {
            defer { sending = false }
            do {
                try await client.sendFleetPrompt(host: host, pane: pane, text: text)
                if PromptComposerRules.shouldClearDraft(current: prompt, submitted: submitted, revision: draftRevision, submittedRevision: submittedRevision) {
                    prompt = ""
                }
                feedback = PromptFeedback(message: String(localized: "Sent and submitted"), succeeded: true)
            } catch {
                feedback = PromptFeedback(message: error.localizedDescription, succeeded: false)
            }
        }
    }
}

struct WorkPromptComposer: View {
    let work: TendWorkGroup
    @ObservedObject var model: AppModel
    @State private var prompt = ""
    @State private var sending = false
    @State private var feedback: PromptFeedback?
    @State private var draftRevision = UUID()
    @FocusState private var promptFocused: Bool

    private var promptHosts: [TendFleetHostIdentity] {
        work.participants.filter { $0.pane != nil }.map(\.host)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            Text("Message everyone on this task")
                .font(.headline)
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    workPromptField
                    sendControls.fixedSize()
                }
                VStack(alignment: .trailing, spacing: 8) {
                    workPromptField
                    sendControls
                }
            }
            if promptHosts.contains(where: { !$0.local && $0.mode != "control" }) {
                Text("This host is registered in observe mode. Change it to control to send prompts.")
                    .font(TendType.meta)
                    .foregroundStyle(.orange)
            }
        }
        .background(PromptComposerSendKey(focused: promptFocused, send: send))
        .padding(14)
        .background(TendTheme.panelFill, in: RoundedRectangle(cornerRadius: TendTheme.panelRadius, style: .continuous))
    }

    private var workPromptField: some View {
        TextField("Send the next instruction to every live collaborator", text: Binding(
            get: { prompt },
            set: { prompt = $0; draftRevision = UUID() }
        ), axis: .vertical)
            .lineLimit(1...4)
            .focused($promptFocused)
            .tendFieldChrome(focused: promptFocused)
            .onSubmit(send)
    }

    private var sendControls: some View {
        HStack(spacing: 8) {
            PromptComposerStatus(feedback: feedback)
            workSendButton
        }
    }

    private var workSendButton: some View {
        Button("Send to \(work.participants.count)", action: send)
            .buttonStyle(.tendPrimary)
            .disabled(!PromptComposerRules.canSend(prompt: prompt, sending: sending, hosts: promptHosts))
    }

    private func send() {
        guard PromptComposerRules.canSend(prompt: prompt, sending: sending, hosts: promptHosts) else { return }
        let submitted = prompt
        let submittedRevision = draftRevision
        let text = submitted.trimmingCharacters(in: .whitespacesAndNewlines)
        sending = true
        feedback = nil
        Task {
            defer { sending = false }
            do {
                let count = try await model.prompt(work: work, text: text)
                if PromptComposerRules.shouldClearDraft(current: prompt, submitted: submitted, revision: draftRevision, submittedRevision: submittedRevision) {
                    prompt = ""
                }
                feedback = PromptFeedback(
                    message: String(localized: "Sent to \(count) collaborators"),
                    succeeded: true
                )
            } catch {
                feedback = PromptFeedback(message: error.localizedDescription, succeeded: false)
            }
        }
    }
}

struct HostIdentityBadge: View {
    private let alias: String
    private let local: Bool
    private let state: String
    private let size: CGFloat

    init(host: TendFleetHost, size: CGFloat = 26) {
        alias = host.alias
        local = host.local
        state = host.state
        self.size = size
    }

    init(identity: TendFleetHostIdentity, size: CGFloat = 26) {
        alias = identity.alias
        local = identity.local
        state = identity.state
        self.size = size
    }

    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: size * 0.25, style: .continuous)
                .fill(identityColor.opacity(0.14))
            Image(systemName: local ? "laptopcomputer" : "server.rack")
                // Sized from a fraction of the disc it sits in, not a text role.
                .font(.system(size: size * 0.46, weight: .medium)) // type-ramp: exempt
                .foregroundStyle(identityColor)
        }
        .frame(width: size, height: size)
        .overlay(alignment: .bottomTrailing) {
            Circle()
                .fill(fleetHostColor(state))
                .frame(width: max(6, size * 0.24), height: max(6, size * 0.24))
                .overlay(Circle().stroke(Color(nsColor: .windowBackgroundColor), lineWidth: 1.5))
                .offset(x: 2, y: 2)
        }
        .help(Text(verbatim: "\(alias) · \(fleetHostStateLabel(state))"))
    }

    /// A stable per-host accent makes a host recognizable even when every
    /// machine is currently in the same fleet state. The status dot remains
    /// reserved for live health/attention state.
    private var identityColor: Color {
        let palette: [Color] = [.blue, .indigo, .purple, .pink, .orange, .teal, .mint]
        let fingerprint = alias.utf8.reduce(UInt(0)) { ($0 &* 31) &+ UInt($1) }
        return palette[Int(fingerprint % UInt(palette.count))]
    }
}

struct DetachedModuleView: View {
    let route: TendModuleRoute
    @ObservedObject var model: AppModel

    var body: some View {
        switch route {
        case .shell(let id):
            if let session = model.sessions.first(where: { $0.id == id }) {
                TerminalPane(
                    client: model.client,
                    sessionID: session.id,
                    replayInitialHistory: true
                )
            } else {
                moduleMissing("Native shell is no longer available")
            }
        case .fleetPane(let id):
            if let pane = model.executionSnapshot.watchPane(id: id) {
                FleetPaneModuleView(pane: pane, model: model)
            } else {
                moduleMissing("This pane is no longer available")
            }
        }
    }

    private func moduleMissing(_ text: LocalizedStringKey) -> some View {
        ConsoleUnavailableView(
            title: "Module unavailable",
            systemImage: "terminal.fill",
            description: text
        )
        .frame(minWidth: 680, minHeight: 480)
    }
}

struct ConsoleUnavailableView: View {
    let title: LocalizedStringKey
    let systemImage: String
    let description: LocalizedStringKey

    var body: some View {
        VStack(spacing: 9) {
            Image(systemName: systemImage)
                .font(TendType.emptyIcon)
                .foregroundStyle(.secondary)
            Text(title).font(.headline)
            Text(description)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

private extension String {
    var nonEmpty: String? { isEmpty ? nil : self }
}

/// The Work templates: pipelines and the routes that pick them per host.
/// Opened from Start Work; a template's Start button goes back to it.
struct WorkTemplatesSheet: View {
    @ObservedObject var model: AppModel
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("Work Templates")
                    .font(TendType.page)
                Spacer()
                Button("Done") { model.isPresentingTemplates = false }
                    .buttonStyle(.tendPrimary)
                    .keyboardShortcut(.defaultAction)
            }
            .padding(16)
            Divider()
            WorkCommandCenterView(model: model, pipelinesOnly: true)
        }
        .frame(minWidth: 860, idealWidth: 960, minHeight: 600, idealHeight: 720)
        .sheet(item: $model.pipelineEditorTarget) { target in
            PipelineEditorView(target: target, model: model)
        }
    }
}

/// A Work ID made from the task, for a launch that names none: the task's
/// first few words in lower case, joined by hyphens, the date, and a random
/// suffix fixed for the form, so two launches never share an identity (a
/// shared one would converge onto the other Work). A task with no Latin
/// words gets `work-…`.
enum WorkStartID {
    /// Six random base-36 characters.
    static func suffix() -> String {
        let alphabet = Array("abcdefghijklmnopqrstuvwxyz0123456789")
        return String((0..<6).map { _ in alphabet.randomElement()! })
    }

    static func make(task: String, at date: Date, suffix: String) -> String {
        let words = task.lowercased()
            .split { !($0.isASCII && ($0.isLetter || $0.isNumber)) }
            .prefix(4)
            .map(String.init)
        let stem = words.isEmpty ? "work" : String(words.joined(separator: "-").prefix(32))
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.dateFormat = "MMdd"
        return "\(stem)-\(formatter.string(from: date))-\(suffix)"
    }
}
