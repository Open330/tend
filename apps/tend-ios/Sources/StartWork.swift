// Start a task on the dashboard host, or choose a configured team and
// placement. Device scope and owner authentication gate both launch paths.
import LocalAuthentication
import SwiftUI

struct StartWorkView: View {
    let onTaskStarted: (StartedWork) -> Void
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var task = ""
    @State private var host = ""
    @State private var folder = ""
    /// The folder the person chose by hand; "": the form chose, or none is.
    @State private var pickedFolder = ""
    /// The folders the picker lists: the first ones, or a search's matches.
    @State private var folders: [String] = []
    @State private var folderSearch = ""
    @State private var folderSearchProblem: String?
    /// The search the folder list answers; while another is typed, `folder`
    /// is not the one meant and the task cannot start.
    @State private var answeredSearch = ""
    @State private var pipeline = ""
    @State private var agent = ""
    @State private var useWorktree = false
    @State private var useTeam = false
    @State private var showOptions = false
    @State private var loadedHost = ""
    @State private var projectReload = 0
    @State private var lastRequest: StartWorkRequest?
    @State private var preview: TaskPreview?
    @State private var previewStarted = false
    @State private var previewProblem: String?
    @State private var previewFor: StartWorkRequest?
    @State private var sharedCheckout = false
    @State private var unattendedChoices: [String: Bool] = [:]
    @State private var savedResult: StartedWork?
    @State private var restoreSourcePreference = false
    @State private var options: WorkOptions?
    @State private var optionsProblem: String?
    @State private var starting = false
    @State private var problem: String?
    @FocusState private var taskFocused: Bool

    /// Hosts that can take work: online, in control mode.
    private var hosts: [FleetHost] {
        (model.visibleFleet?.ordered ?? []).filter { $0.online && ($0.local || $0.control) }
    }

    private var usesPipeline: Bool {
        useTeam || options?.task == nil || (options?.task?.agents.isEmpty == true && options?.pipelines.isEmpty == false)
    }
    private var selectedHost: FleetHost? { hosts.first { $0.alias == host } }
    private var prompt: String { task.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var searchedFolder: String { folderSearch.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var canStart: Bool {
        guard model.canStartWork, !starting, !prompt.isEmpty, prompt.utf8.count <= 8192,
              !host.isEmpty, loadedHost == host, selectedHost != nil,
              let options, options.allowed, folders.contains(folder),
              answeredSearch == searchedFolder
        else { return false }
        if usesPipeline { return options.pipelines.contains { $0.name == pipeline } }
        guard let preview, previewFor == previewRequest, preview.blocked == nil,
              options.task?.agents.contains(where: { $0.id == agent }) == true else { return false }
        return useWorktree ? preview.worktreeBlocked == nil : !preview.busy || sharedCheckout
    }

    var body: some View {
        NavigationStack {
            Form {
                if !model.operates {
                    Section { DecideOnlyNotice() }
                        .listRowInsets(EdgeInsets())
                        .listRowBackground(Color.clear)
                } else {
                    if let options, !options.allowed {
                        Section {
                            WorkStartOffNotice(dashboard: model.pairing?.origin.display ?? "")
                        }
                        .listRowInsets(EdgeInsets())
                        .listRowBackground(Color.clear)
                    }
                    Section {
                        ZStack(alignment: .topLeading) {
                            if task.isEmpty {
                                Text("What needs to get done? For example: fix the login timeout on slow networks and add a test.")
                                    .font(TendType.body)
                                    .foregroundStyle(TendInk.tertiary)
                                    .padding(.top, 8)
                                    .padding(.leading, 4)
                                    .allowsHitTesting(false)
                            }
                            TextEditor(text: $task)
                                .font(TendType.body)
                                .frame(minHeight: 140)
                                .focused($taskFocused)
                                .accessibilityIdentifier("workTask")
                        }
                    }
                    if let options, options.allowed {
                        Section {
                            if options.projects.isEmpty {
                                Text("No registered project folders on \(host).")
                                    .font(TendType.body.weight(.semibold))
                                Text("On the host, add an absolute folder path to `work_projects` under `[dashboard]` in the Tend config. Restart tendd on the dashboard host if you changed its config.")
                                    .font(TendType.meta)
                                    .foregroundStyle(TendInk.secondary)
                                Button("Refresh projects") { projectReload += 1 }
                            } else {
                                Picker(String(localized: "Project"), selection: folderPick) {
                                    if folder.isEmpty { Text("Choose a folder").tag("") }
                                    ForEach(folders, id: \.self) { path in
                                        Text(verbatim: path).tag(path)
                                    }
                                }
                                .accessibilityIdentifier("workProject")
                                if options.projectsTruncated {
                                    TextField("Find another folder", text: $folderSearch)
                                        .textInputAutocapitalization(.never)
                                        .autocorrectionDisabled()
                                        .submitLabel(.search)
                                        .accessibilityIdentifier("workFolderSearch")
                                    if let folderSearchProblem {
                                        Text(verbatim: folderSearchProblem)
                                            .font(TendType.meta).foregroundStyle(TendInk.secondary)
                                    }
                                }
                            }
                            if let quick = options.task, !usesPipeline {
                                if quick.agents.isEmpty {
                                    Text("Install a supported agent on the dashboard host to start a task.")
                                        .font(TendType.meta)
                                        .foregroundStyle(TendInk.secondary)
                                } else {
                                    Picker(String(localized: "Agent"), selection: $agent) {
                                        if agent.isEmpty { Text("Choose an agent").tag("") }
                                        ForEach(quick.agents) { agent in
                                            Text(verbatim: agent.label).tag(agent.id)
                                        }
                                    }
                                    .accessibilityIdentifier("workAgent")
                                    Picker(String(localized: "Where to edit"), selection: Binding(
                                        get: { useWorktree },
                                        set: { useWorktree = $0; restoreSourcePreference = false }
                                    )) {
                                        Text("Use this checkout").tag(false)
                                        Text("Use a separate worktree").tag(true)
                                    }
                                    .accessibilityIdentifier("workCheckout")
                                    Toggle("Run unattended", isOn: unattendedPreference)
                                        .accessibilityIdentifier("workUnattended")
                                    Text("Skips permission prompts for this project. The agent can edit files and run commands with your access.")
                                        .font(TendType.meta).foregroundStyle(TendInk.secondary)
                                    if let previewProblem {
                                        Text(verbatim: previewProblem).font(TendType.meta).foregroundStyle(TendInk.secondary)
                                    } else if let reason = preview?.blocked?.message {
                                        Text(verbatim: reason).font(TendType.meta).foregroundStyle(TendInk.secondary)
                                    } else if useWorktree && preview?.worktreeBlocked != nil {
                                        Text("A separate worktree is unavailable for this project. Choose Use this checkout.")
                                            .font(TendType.meta).foregroundStyle(TendInk.secondary)
                                    } else if useWorktree && preview?.dirty == true {
                                        Text("The separate worktree starts from the last commit. It will leave out uncommitted edits.")
                                            .font(TendType.meta).foregroundStyle(TendInk.secondary)
                                    } else if preview?.recommendWorktree == true {
                                        if let branch = preview?.base {
                                            Text("Another task is using this checkout. A separate worktree starts from \(branch).")
                                                .font(TendType.meta).foregroundStyle(TendInk.secondary)
                                        } else {
                                            Text("Another task is using this checkout. Consider using a separate worktree.")
                                                .font(TendType.meta).foregroundStyle(TendInk.secondary)
                                        }
                                    }
                                    if let titles = preview?.busyTitles, !titles.isEmpty {
                                        Text("Using this checkout: \(titles.joined(separator: ", ")).")
                                            .font(TendType.meta).foregroundStyle(TendInk.secondary)
                                    }
                                    if !useWorktree, preview?.busy == true {
                                        Toggle(String(localized: "Use this checkout for both tasks"), isOn: $sharedCheckout)
                                    }
                                    if let steps = preview?.firstRun, !steps.isEmpty, preview?.blocked == nil {
                                        DisclosureGroup(String(localized: "What you'll see next")) {
                                            Text("The first time the agent starts in a folder, its provider may ask these. Tend never answers them for you.")
                                                .font(TendType.meta).foregroundStyle(TendInk.secondary)
                                            ForEach(Array(steps.enumerated()), id: \.offset) { index, step in
                                                Text(verbatim: "\(index + 1). \(TendFirstRun.line(step))")
                                                    .font(TendType.meta)
                                            }
                                        }
                                        .font(TendType.meta)
                                        .accessibilityIdentifier("workFirstRun")
                                    }
                                }
                            }
                        }
                    } else if let optionsProblem {
                        Label(optionsProblem, systemImage: "exclamationmark.triangle")
                            .font(TendType.meta)
                            .foregroundStyle(TendInk.secondary)
                    } else if options == nil {
                        ProgressView()
                    }
                    Section {
                        DisclosureGroup(String(localized: "Task options"), isExpanded: $showOptions) {
                            Picker(String(localized: "Host"), selection: $host) {
                                ForEach(hosts) { host in
                                    Text(verbatim: host.local ? String(localized: "\(host.alias) (dashboard host)") : host.alias)
                                        .tag(host.alias)
                                }
                            }
                            .accessibilityIdentifier("workHost")
                            if options?.task != nil {
                                Toggle(String(localized: "Use a team or route"), isOn: $useTeam)
                            }
                            if let options, options.allowed, usesPipeline {
                                if options.pipelines.isEmpty {
                                    Label(String(localized: "No teams are configured on \(host)."), systemImage: "exclamationmark.triangle")
                                        .font(TendType.meta)
                                        .foregroundStyle(TendPalette.orange)
                                } else {
                                    Picker(String(localized: "Team"), selection: $pipeline) {
                                        ForEach(options.pipelines) { pipeline in
                                            Text(verbatim: pipeline.name).tag(pipeline.name)
                                        }
                                    }
                                    .accessibilityIdentifier("workPipeline")
                                }
                            }
                        }
                    }
                    if let problem {
                        Section {
                            Label(problem, systemImage: "exclamationmark.circle")
                                .foregroundStyle(TendPalette.red)
                                .accessibilityIdentifier("workProblem")
                            if let savedResult, savedResult.boardID != nil {
                                Button(String(localized: "Open task")) {
                                    onTaskStarted(savedResult)
                                    dismiss()
                                }
                            }
                        }
                    }
                }
            }
            .scrollContentBackground(.hidden)
            .background(TendSurface.panel)
            .navigationTitle(String(localized: "Start task"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(String(localized: "Cancel")) { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    if starting {
                        ProgressView()
                    } else {
                        Button(isRetry ? String(localized: "Retry task") : String(localized: "Start")) { Task { await start() } }
                            .disabled(!canStart)
                            .accessibilityIdentifier("workStart")
                    }
                }
            }
            .onAppear { taskFocused = true }
            .onChange(of: hosts.map(\.alias), initial: true) { _, aliases in
                if !aliases.contains(host) { host = aliases.first ?? "" }
            }
            .task(id: OptionsLoad(host: host, reload: projectReload)) { await loadOptions(for: host) }
            .task(id: folderSearch) { await findFolders() }
            .task(id: previewRequest) { await loadPreview() }
            .onChange(of: folder) { _, _ in
                // Their own pick settles a search still unanswered.
                answeredSearch = searchedFolder
                restoreCheckoutChoice()
            }
            // The device lost the launch capability (narrowed, or the dashboard stopped
            // offering it) while the sheet was open.
            .onChange(of: model.canStartWork) { _, allowed in
                if !allowed { dismiss() }
            }
        }
    }

    private struct OptionsLoad: Equatable {
        let host: String
        let reload: Int
    }

    private var isRetry: Bool {
        guard savedResult?.state == "launch_failed", let lastRequest else { return false }
        return currentRequest(key: lastRequest.idempotencyKey) == lastRequest
    }

    private func checkoutPreference(source: String?) -> String {
        let dashboard = model.pairing?.origin.display ?? ""
        return "tend.task.checkoutMode.\(dashboard).\(host).\(source ?? folder)"
    }

    private var unattendedPreference: Binding<Bool> {
        let origin = model.pairing?.origin.display ?? ""
        let parts = [origin, host, folder].map { "\($0.utf8.count):\($0)" }
        let key = "tend.task.runUnattended." + parts.joined()
        return Binding(
            get: { unattendedChoices[key] ?? UserDefaults.standard.bool(forKey: key) },
            set: { value in
                unattendedChoices[key] = value
                UserDefaults.standard.set(value, forKey: key)
            }
        )
    }

    /// The picker's choice, told apart from one the form makes itself.
    private var folderPick: Binding<String> {
        Binding(get: { folder }, set: { folder = $0; pickedFolder = $0 })
    }

    private func restoreCheckoutChoice() {
        useWorktree = UserDefaults.standard.bool(forKey: checkoutPreference(source: nil))
        restoreSourcePreference = true
    }

    private func loadOptions(for requestedHost: String) async {
        guard model.operates, !requestedHost.isEmpty else { return }
        options = nil
        optionsProblem = nil
        folderSearch = ""
        pickedFolder = ""
        answeredSearch = ""
        folderSearchProblem = nil
        do {
            let loaded = try await model.workOptions(host: requestedHost)
            guard !Task.isCancelled, host == requestedHost else { return }
            if !loaded.projects.contains(folder) { folder = loaded.projects.first ?? "" }
            folders = loaded.projects
            if !loaded.pipelines.contains(where: { $0.name == pipeline }) {
                pipeline = loaded.pipelines.first?.name ?? ""
            }
            agent = loaded.task?.defaultAgent ?? ""
            useTeam = false
            if loaded.task == nil || (loaded.task?.agents.isEmpty == true && !loaded.pipelines.isEmpty) {
                showOptions = true
            }
            restoreCheckoutChoice()
            loadedHost = requestedHost
            options = loaded
        } catch {
            guard !Task.isCancelled, host == requestedHost else { return }
            optionsProblem = error.localizedDescription
        }
    }

    /// Lists the folders on this host whose name matches what was typed.
    private func findFolders() async {
        guard let options, options.projectsTruncated, loadedHost == host else { return }
        let requestedHost = host
        let name = searchedFolder
        folderSearchProblem = nil
        guard !name.isEmpty else {
            folders = options.listed(keeping: folder)
            answeredSearch = ""
            return
        }
        do {
            try await Task.sleep(for: .milliseconds(300))
            let found = try await model.workOptions(host: requestedHost, find: name)
            // Already settled: the person picked a folder meanwhile.
            guard !Task.isCancelled, answeredSearch != name,
                  host == requestedHost, loadedHost == requestedHost else { return }
            folders = found.projects
            answeredSearch = name
            folder = WorkOptions.chosen(among: found.projects, picked: pickedFolder)
            if folder != pickedFolder { pickedFolder = "" }
            if found.projects.isEmpty {
                folderSearchProblem = String(localized: "No folder on \(requestedHost) matches.")
            } else if found.projectsTruncated {
                folderSearchProblem = String(localized: "More folders match. Type more of the name.")
            }
        } catch {
            guard !Task.isCancelled, host == requestedHost else { return }
            folderSearchProblem = error.localizedDescription
        }
    }

    private var previewRequest: StartWorkRequest? {
        guard !usesPipeline, loadedHost == host, !folder.isEmpty, !agent.isEmpty,
              !prompt.isEmpty, prompt.utf8.count <= 8192 else { return nil }
        return currentRequest(key: "", reviewing: true)
    }

    private func loadPreview() async {
        preview = nil
        previewFor = nil
        previewProblem = nil
        sharedCheckout = false
        guard let request = previewRequest else { return }
        do {
            if previewStarted { try await Task.sleep(for: .milliseconds(150)) }
            previewStarted = true
            let info = try await model.taskPreview(request)
            guard !Task.isCancelled, request == previewRequest else { return }
            if restoreSourcePreference {
                restoreSourcePreference = false
                useWorktree = UserDefaults.standard.bool(forKey: checkoutPreference(source: info.source))
            }
            preview = info
            previewFor = request
        } catch {
            guard !Task.isCancelled, request == previewRequest else { return }
            previewProblem = error.localizedDescription
        }
    }

    private func currentRequest(key: String, reviewing: Bool = false) -> StartWorkRequest {
        .init(
            idempotencyKey: key, host: host, project: folder,
            pipeline: usesPipeline ? pipeline : nil, request: prompt,
            agent: usesPipeline ? nil : agent, worktree: !usesPipeline && useWorktree,
            sharedCheckout: !reviewing && !usesPipeline && !useWorktree && sharedCheckout,
            bypassPermissions: !reviewing && !usesPipeline && unattendedPreference.wrappedValue,
            expectHead: reviewing || usesPipeline ? nil : preview?.headCommit,
            previewReceipt: reviewing || usesPipeline ? nil : preview?.previewReceipt
        )
    }

    private func start() async {
        guard canStart else { return }
        problem = nil
        let pairing = model.pairing
        var request = currentRequest(key: lastRequest?.idempotencyKey ?? UUID().uuidString)
        if request != lastRequest { request.idempotencyKey = UUID().uuidString }
        let preference = checkoutPreference(source: preview?.source)
        let retry = isRetry
        starting = true
        let confirmed = await Self.confirmOwner(reason: String(localized: "Start agents on \(request.host)"))
        starting = false
        guard confirmed else {
            problem = String(localized: "Face ID or the passcode is needed to start a task.")
            return
        }
        // The device scope or the entered choices may change during Face ID.
        guard canStart, model.pairing == pairing, request == currentRequest(key: request.idempotencyKey) else {
            problem = String(localized: "Task options changed. Check them and try again.")
            return
        }
        starting = true
        defer { starting = false }
        lastRequest = request
        savedResult = nil
        do {
            let started = try await model.startWork(request, retry: retry)
            switch started.state {
            case "started":
                if request.agent != nil, model.pairing == pairing {
                    UserDefaults.standard.set(request.worktree, forKey: preference)
                    onTaskStarted(started)
                }
                dismiss()
            case "launch_failed":
                savedResult = started
                problem = started.detail ?? String(localized: "The task could not start.")
            case "unknown", "reserved":
                savedResult = started
                let context = String(localized: "The task may have started. Check \(request.host) before starting another task.")
                problem = [context, started.detail].compactMap { $0 }.joined(separator: " ")
            default:
                lastRequest = nil
                savedResult = nil
                problem = started.detail ?? String(localized: "\(request.host) did not start it.")
                await loadPreview()
            }
        } catch DashboardError.server(412, let message) {
            problem = message
            await loadPreview()
        } catch {
            problem = error.localizedDescription
        }
    }

    /// Face ID, Touch ID or the passcode. UI tests run on a simulator with
    /// no enrolled biometrics and no passcode: they pass `-TendSkipOwnerCheck`.
    static func confirmOwner(reason: String) async -> Bool {
        #if DEBUG
        if ProcessInfo.processInfo.arguments.contains("-TendSkipOwnerCheck") { return true }
        #endif
        let context = LAContext()
        var error: NSError?
        guard context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &error) else { return false }
        return (try? await context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason)) ?? false
    }
}

/// Why Start can never be tapped here, who can change it, and what still
/// works.
struct WorkStartOffNotice: View {
    let dashboard: String

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(String(localized: "Starting work is turned off"), systemImage: "lock")
                .font(TendType.body.weight(.semibold))
            Text("The dashboard at \(dashboard) does not start work for anyone, from the web or from this device. Whoever runs that host can turn it on: set `allow_work_start = true` under `[dashboard]` in its tend config, then restart tendd.")
                .font(TendType.meta)
                .foregroundStyle(TendInk.secondary)
                .fixedSize(horizontal: false, vertical: true)
            Text("Deciding, and watching hosts and agents, keep working.")
                .font(TendType.meta)
                .foregroundStyle(TendInk.tertiary)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .tendCard()
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("workStartOff")
    }
}
