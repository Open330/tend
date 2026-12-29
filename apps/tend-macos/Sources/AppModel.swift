import Foundation
import Combine

enum TendSidebarSelection: Codable, Hashable, Sendable {
    case workBoard
    case watch
    case inbox
    case ask
    case work(TendWorkIdentity)
    case agent(String)
    case host(String)
    case fleetSession(TendWatchSessionIdentity)
    case fleetWindow(TendWatchWindowIdentity)
    case shell(String)
    case pane(TendWatchPaneIdentity)
    case file(TendFileLocation)
}

enum TendSidebarMode: String, CaseIterable, Identifiable {
    case work
    case watch
    case inbox
    /// Global Ask and its conversations. Its own container: a question to a
    /// provider is not a request from an agent, which is what Inbox holds.
    case ask
    case shells
    case files

    var id: Self { self }

    /// The lists on the activity rail. Work units live on Home, so the Work
    /// list has no place of its own there.
    static let railModes: [TendSidebarMode] = [.watch, .inbox, .ask, .shells, .files]

    var title: String {
        switch self {
        case .work: String(localized: "Work")
        case .watch: String(localized: "Explore")
        case .inbox: String(localized: "Messages")
        case .ask: String(localized: "Ask")
        case .shells: String(localized: "Shells")
        case .files: String(localized: "Files")
        }
    }

    /// Placeholder of the sidebar filter field while this container is shown.
    var filterPrompt: String {
        switch self {
        case .work: String(localized: "Filter work")
        case .watch: String(localized: "Filter Explore")
        case .inbox: String(localized: "Filter messages")
        case .ask: String(localized: "Filter conversations")
        case .shells: String(localized: "Filter shells")
        case .files: String(localized: "Filter files")
        }
    }

    var systemImage: String {
        switch self {
        case .work: "square.stack.3d.up"
        case .watch: "sidebar.left"
        case .inbox: "tray.full"
        case .ask: "sparkles"
        case .shells: "terminal"
        case .files: "folder"
        }
    }
}

struct TendHostRegistrationRequest: Sendable {
    let alias: String
    let ssh: String
    let mode: String
    let connect: String
    let tendPath: String
    let remoteSocket: String?
    let overwrite: Bool
}

private struct TendInboxFetch: Sendable {
    let target: TendWatchPane
    let mailbox: TendCollaborationMailbox?
    let error: String?
}

@MainActor
final class AppModel: ObservableObject {
    @Published var fileRoot: TendFileLocation?
    @Published var browsedFiles: [TendFileLocation] = []

    enum ConnectionState: Equatable {
        case connecting
        case connected
        case upgradeRequired(String)
        case failed(String)
    }

    @Published private(set) var sessions: [TendSession] = []
    @Published private(set) var pipelineRuns: [TendPipelineRun] = []
    @Published private(set) var executionSnapshot = TendExecutionSnapshot.empty {
        // WS-A: every snapshot, from either refresh path, updates unread state.
        didSet {
            executionRevision &+= 1
            // Limit policies cover only this Mac's own agents.
            TendLimitCoverage.setLocalAgents(Set(
                executionSnapshot.hostedAgents.lazy.filter(\.host.local).map(\.agent.agentSessionID)
            ))
            attention.ingest(executionSnapshot)
            // A host that left control mode (or the Fleet) takes its review
            // diffs with it, shown or not.
            ReviewEvidenceStore.shared.hostsChanged(executionSnapshot.hosts.map { ($0.alias, $0.local, $0.mode) })
        }
    }
    /// Bumped on every `executionSnapshot` assignment: a cheap "did the
    /// snapshot change" for observers that would otherwise compare it.
    private(set) var executionRevision: UInt64 = 0
    @Published private(set) var workGroups: [TendWorkGroup] = []
    @Published private(set) var hostedAgents: [TendHostedAgent] = []
    /// `hostedAgents` by id, and by host and agent session, built with them
    /// off the main thread; lookups on every redraw use these, not a scan.
    private(set) var hostedAgentIndex = TendHostedAgentIndex()
    /// The agents of this connection were read and published at least once,
    /// also when there are none; until then `hostedAgents` is empty or from
    /// an earlier connection.
    @Published private(set) var hasLoadedAgents = false
    /// Bumped whenever `hostedAgents` or `operatorMessages` is published, so
    /// a projection of them can tell it is current without comparing.
    private(set) var hostedAgentsRevision: UInt64 = 0
    /// Bumped when an asking agent's id or checkout changes (all a decision
    /// reads from its asker).
    private(set) var askersRevision: UInt64 = 0
    /// What Home's board draws, published only when that changes.
    let homeBoard = FleetHomeBoard()
    /// What the workbench window's chrome draws, published on change.
    let chrome = TendWindowChrome()
    private(set) var operatorMessagesRevision: UInt64 = 0
    /// Materialized off the main actor, once per workspace projection.
    @Published private(set) var homeWorks: [FleetWork] = []
    @Published private(set) var workspaceRevision: UInt64 = 0
    @Published var sidebarSelection: TendSidebarSelection? {
        didSet {
            // Coming back to Home folds the lists away again.
            if Self.isHome(sidebarSelection), !Self.isHome(oldValue) { showsListOverHome = false }
            if dialogHandoff != nil { dialogHandoffNavigated() }
            // Left before it attached: coming back later does not type.
            if let typingPane, oldValue == .pane(typingPane), sidebarSelection != oldValue { self.typingPane = nil }
        }
    }
    @Published var sidebarMode: TendSidebarMode = .watch
    /// A list chosen on the rail while Home is in front shows beside it.
    @Published var showsListOverHome = false

    /// Home and the Work pages opened from it: the units of work, which
    /// Home manages, so no list column is needed beside them.
    static func isHome(_ selection: TendSidebarSelection?) -> Bool {
        switch selection {
        case .workBoard, .work: true
        default: false
        }
    }

    var isHomeEditor: Bool { Self.isHome(sidebarSelection) }

    /// The list column folds away whenever Home (or a Work page) is the
    /// focused editor, however it got there, until a list is chosen.
    var isSidebarListCollapsed: Bool { isHomeEditor && !showsListOverHome }

    /// The activity rail's Home: bring Home to the front, lists folded.
    func showHome() {
        // Re-selecting brings the Home tab to the front even when the
        // selection already names it.
        if sidebarSelection == .workBoard { sidebarSelection = nil }
        select(.workBoard)
        showsListOverHome = false
    }
    @Published var watchSelection: TendWatchPaneIdentity?
    @Published private(set) var connectionState: ConnectionState = .connecting
    @Published private(set) var isCreatingSession = false
    @Published private(set) var isTerminatingSession = false
    @Published private(set) var isAttachingPane = false
    @Published private(set) var attachError: String?
    @Published var isPresentingFleetDispatch = false
    @Published private(set) var askUsesSnapshots = false
    @Published var isPresentingWorkStart = false
    @Published var workStartUsesTeam = false
    /// The Work templates (pipelines and routes), opened from Start Work.
    @Published var isPresentingTemplates = false
    /// The Save / Restore snapshot sheet, when one is up. WS-F: snapshot
    @Published var sessionSnapshotSheet: TendSessionSnapshotSheet?
    /// Pipeline the Start Work sheet should preselect when opened from a
    /// pipeline card; nil leaves the route default.
    @Published var workStartPreselectedPipeline: String?
    /// A template chosen in the template manager over an open Start Work.
    @Published var workStartTemplateChoice: TendTemplateChoice?
    /// Routes, pipelines, skills, and presets from `tend work options` on
    /// the local host. Per-host copies live in `workOptionsByHost`.
    @Published private(set) var workOptions: TendWorkOptions?
    @Published private(set) var workOptionsByHost: [String: TendWorkOptions] = [:]
    @Published private(set) var workOptionsErrorsByHost: [String: String] = [:]
    @Published private(set) var workOptionsError: String?
    @Published private(set) var isLoadingWorkOptions = false
    @Published private(set) var isApplyingWorkPreset = false
    @Published private(set) var isSavingPipeline = false
    @Published private(set) var pipelineEditorError: String?
    /// Host the Start Work sheet should preselect; nil is local.
    @Published var workStartPreselectedHost: String?
    /// The pipeline editor sheet: which host's config it edits and which
    /// pipeline (nil creates a new one).
    @Published var pipelineEditorTarget: TendPipelineEditorTarget?
    /// Whether the connected daemon can run Work commands on fleet hosts.
    @Published private(set) var supportsHostWorkCommands = false
    @Published private(set) var isStartingWork = false
    // WS-B: new agent — the launcher holds the sheet's state; this mirror
    // lets menu items (which observe AppModel only) disable while starting.
    let agentLauncher = TendAgentLauncher()
    @Published var isStartingAgent = false
    /// The last dry-run result, shown in the sheet so the operator sees the
    /// exact agents and prompts before launching for real.
    @Published private(set) var workStartPlan: TendWorkStartResult?
    @Published private(set) var workStartStatus: String?
    @Published private(set) var workStartError: String?
    @Published var isConfirmingDaemonReplacement = false
    @Published private(set) var askEntries: [TendAskEntry] = []
    @Published private(set) var askConversations: [TendAskConversation] = []
    @Published private(set) var activeAskConversationID: String?
    @Published private(set) var askAgent = "claude"
    @Published private(set) var askEnabled: Bool?
    @Published private(set) var askPermissionMode: String?
    private var askRuntimeID: UUID?
    private var checkedAskSendObserved = false
    @Published private(set) var askNeedsRuntimeStatus = false
    @Published private(set) var askHostNeedsUpdate = false
    @Published private(set) var askConfigurationPendingReload = false
    /// The boot id from the last successful `hello` — every refresh and
    /// every Fleet stream (re)connect — or from the daemon that served the
    /// last config write. Part of `localDaemonIdentity`.
    @Published private(set) var localDaemonBootID: String?
    /// The last successful `hello` carried no boot id (an older tendd).
    @Published private(set) var localDaemonLacksBootID = false
    /// The generation from the same `hello` as `localDaemonBootID`.
    @Published private(set) var localDaemonGeneration: UInt64?
    /// Bumped whenever earlier identity evidence stops counting (a new
    /// connection, a config write). A hello or pid lookup that began under an
    /// older epoch is dropped: it may describe the daemon from before.
    private var daemonIdentityEpoch: UInt64 = 0
    /// The pid of the process that owns tendd's socket; nil until known.
    /// Looked up only for a daemon without a boot id, after a connection or
    /// an observed disconnect. Part of `localDaemonIdentity`.
    @Published private(set) var localDaemonPID: Int32?
    /// The next hello from a daemon without a boot id should look the socket
    /// owner up again: set on connecting and on every observed failure.
    private var daemonPIDLookupDue = false
    private var daemonPIDLookupTask: Task<Void, Never>?
    private var daemonPIDLookupAgain = false
    /// Daemon replacements ("Reload tendd") that completed, so a restart the
    /// app made is told apart even when the new process reports the same
    /// generation.
    @Published private(set) var daemonReplacements: UInt64 = 0
    @Published private(set) var isSendingAsk = false
    @Published private(set) var isEnablingAsk = false
    @Published private(set) var askError: String?
    @Published private(set) var askSettingsStatus: String?
    @Published private(set) var askSettingsError: String?
    @Published var pendingYourTurnMessageID: String?
    /// The task unit Home opens its panel for, once: where a provider-dialog
    /// handoff returns the person (C9-B).
    @Published var pendingHomeUnitID: String?
    /// The pane a provider-dialog handoff attaches and focuses
    /// (`answerProviderDialog`, a task's Start).
    @Published var dialogHandoffPane: TendWatchPaneIdentity?
    /// The pane to attach once when its page comes up, for an agent whose
    /// question the person chose to answer (`openWaitingAgent`).
    @Published var typingPane: TendWatchPaneIdentity?
    /// The handoff being followed; read every few hundred ms, so not
    /// published.
    var dialogHandoff: TendDialogHandoff?
    var dialogHandoffTask: Task<Void, Never>?
    @Published private(set) var operatorMessages: [TendOperatorMessage] = []
    @Published private(set) var mailboxRevisions: [String: UInt64] = [:]
    @Published private(set) var isRefreshingInbox = false
    /// Errors that are not tied to one host's mailbox read: opening a
    /// conversation whose agent ended, or a failed mark-read call.
    @Published private(set) var inboxError: String?
    /// Operator-mailbox reads that failed on their most recent attempt, keyed
    /// by host alias. A host leaves the map as soon as one of its reads
    /// succeeds or it is no longer registered; the messages it delivered
    /// earlier stay in `operatorMessages` the whole time. Kept apart from
    /// `inboxError` so one flaky SSH host cannot hide the rest of the Inbox.
    @Published private(set) var inboxHostFailures: [String: String] = [:]
    @Published var isPresentingHostRegistration = false
    @Published private(set) var isRegisteringHost = false
    @Published private(set) var hostRegistrationError: String?
    /// The last agent action (send continue, …) that failed after its
    /// control was clicked; the status bar shows it until dismissed.
    @Published var agentActionError: String?
    /// A short confirmation that an agent action went through.
    @Published var agentActionNotice: String?

    let client: TendIPCClient
    // WS-A: unread state and macOS notifications for agent transitions.
    let attention: TendAgentAttentionCenter
    /// Swaps the app started or follows (switch account and resume).
    let swaps = TendSwapCenter()
    private let daemon: DaemonManager
    private var refreshTask: Task<Void, Never>?
    private var fleetRefreshTask: Task<Void, Never>?
    private var inboxEventTask: Task<Void, Never>?
    private var askEventRefreshTask: Task<Void, Never>?
    private var pipelineEventRefreshTask: Task<Void, Never>?
    private var connectionGeneration: UInt64 = 0
    private let workspaceProjector = TendCoalescedProjection<TendWorkspaceProjection>()
    private var projectionBuiltAt = Date.distantPast
    private var coverageSubscription: AnyCancellable?
    /// `TendPerf` publish counters, installed only when they are on.
    var perfSubscriptions: [AnyCancellable] = []
    /// Held by whichever full or Fleet-event refresh is running.
    private var refreshInFlight = false
    /// A full refresh asked for while the slot was held. It runs once, right
    /// after the slot frees, and resumes everyone who asked meanwhile.
    private var pendingFullRefresh: PendingFullRefresh?
    private var fleetRefreshPending = false
    private var askRefreshPending = false
    private var pipelineRefreshPending = false
    private var lastFleetRefresh = Date.distantPast
    /// Per-host content stamps on screen and still to read
    /// (`fleet_host_revisions_v1`).
    private var fleetStamps = TendFleetStamps()
    /// The live Fleet stream carries per-host stamps, so single hosts can be
    /// read and reconciliation can leave the Fleet to it.
    var fleetDeltasLive: Bool { fleetStamps.deltas }
    /// A Fleet read failed since the last full one: reconciliation repairs.
    private var fleetStale = false
    private var lastFullFleetRead = Date.distantPast
    /// With deltas live, the whole Fleet is still read this often, as a
    /// backstop.
    static let fleetSafetyRead: TimeInterval = 300
    private var askStream = TendStreamLiveness()
    private var pipelineStream = TendStreamLiveness()
    /// Set when the stream asks for a read, cleared only when one succeeds:
    /// reconciliation keeps reading until then, even with the stream open.
    private var askDirty = false
    private var pipelineDirty = false
    /// Full refreshes and stream-asked reads race: only a read that started
    /// after the last one applied may overwrite it.
    private var askFence = TendReadFence()
    private var pipelineFence = TendReadFence()
    private var askStreamLive: Bool { askStream.live && !askDirty }
    private var pipelineStreamLive: Bool { pipelineStream.live && !pipelineDirty }
    private var pendingInboxHosts = Set<String>()
    /// How many mailbox reads have started, so Home can tell a read that
    /// began after an answer from one that began before it.
    private(set) var inboxReadsStarted: UInt64 = 0
    /// Hosts to read again once the running mailbox read is done.
    private var trailingInboxHosts = Set<String>()
    private var shellNumber = 1
    private var lastInboxRefresh = Date.distantPast
    /// When the folded questions were last read (`refreshFoldedQuestions`).
    private var lastFoldedRead = Date.distantPast
    private var inboxReadTokens: [String: String] = [:]

    var isConnected: Bool {
        connectionState == .connected
    }

    var needsWorkConfiguration: Bool {
        guard let workStartError else { return false }
        return workStartError.contains("no [[route]]")
            || workStartError.contains("no pipeline")
            || workStartError.contains("unknown pipeline")
    }

    var agents: [TendAgent] { executionSnapshot.agents }

    /// The listed (not stopped) agent with this id, from the index.
    func hostedAgent(id: String) -> TendHostedAgent? { hostedAgentIndex.byID[id] }

    /// Compact Inbox wording for `inboxHostFailures`, shared with the sidebar.
    var inboxHostFailureSummary: String? {
        TendInboxHostFailureText.summary(inboxHostFailures)
    }

    var fleetHosts: [TendFleetHost] { executionSnapshot.hosts }

    var selectedSessionID: String? {
        guard case let .shell(id) = sidebarSelection else { return nil }
        return id
    }

    /// `launchesDaemon: false` connects only to a tendd already running at
    /// the client's socket and never starts or replaces one.
    init(client: TendIPCClient = TendIPCClient(), launchesDaemon: Bool = true) {
        self.client = client
        daemon = DaemonManager(launchesDaemon: launchesDaemon)
        defer { swaps.attach(self) }
        // WS-A: tests get an in-memory center that never touches
        // UserDefaults, the notification center, or the Dock.
        if Self.isRunningTests() {
            attention = TendAgentAttentionCenter(defaults: nil)
        } else {
            attention = TendAgentAttentionCenter(
                poster: TendUserNotifications.shared,
                settings: { TendNotificationPreferences.current() }
            )
            attention.sendPrompt = { [client] host, pane, text in
                try await client.sendFleetPrompt(host: host, pane: pane, text: text)
            }
            TendUserNotifications.shared.attention = attention
        }
        coverageSubscription = NotificationCenter.default.publisher(for: TendLimitCoverage.didChange)
            .sink { [weak self] _ in
                Task { @MainActor [weak self] in await self?.rebuildWorkspaceProjections() }
            }
        if TendPerf.isEnabled { installPerfCounters() }
        homeBoard.follow(self)
        chrome.follow(self)
    }

    /// Test seam. The app ingests execution snapshots through `refresh`, which
    /// needs a live daemon; tests feed a decoded snapshot directly so inbox
    /// refreshes have hosts to read. Not used by production code.
    func ingestExecutionSnapshotForTesting(_ snapshot: TendExecutionSnapshot) {
        executionSnapshot = snapshot
    }

    func rebuildProjectionsForTesting() async {
        await rebuildWorkspaceProjections()
    }

    nonisolated static func isRunningTests(
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) -> Bool {
        environment["XCTestConfigurationFilePath"] != nil
    }

    func start() {
        guard !Self.isRunningTests() else { return }
        guard refreshTask == nil else { return }
        beginConnection(replacingExistingDaemon: false)
    }

    func replaceRunningDaemon() {
        isConfirmingDaemonReplacement = false
        beginConnection(replacingExistingDaemon: true)
    }

    func retryConnection() {
        beginConnection(replacingExistingDaemon: false)
    }

    private func beginConnection(replacingExistingDaemon: Bool) {
        refreshTask?.cancel()
        fleetRefreshTask?.cancel()
        inboxEventTask?.cancel()
        askEventRefreshTask?.cancel()
        pipelineEventRefreshTask?.cancel()
        fleetRefreshTask = nil
        inboxEventTask = nil
        askEventRefreshTask = nil
        pipelineEventRefreshTask = nil
        fleetRefreshPending = false
        askRefreshPending = false
        pipelineRefreshPending = false
        resetFleetDeltas()
        askPermissionMode = nil
        askRuntimeID = nil
        askNeedsRuntimeStatus = checkedAskSendObserved
        askHostNeedsUpdate = false
        askStream.reset()
        pipelineStream.reset()
        askDirty = false
        pipelineDirty = false
        pendingInboxHosts.removeAll()
        inboxReadTokens.removeAll()
        connectionGeneration &+= 1
        if hasLoadedAgents { hasLoadedAgents = false }
        let generation = connectionGeneration
        _ = fleetStreamOpened() // no stream of the old connection counts as live
        connectionState = .connecting
        localDaemonBootID = nil
        localDaemonLacksBootID = false
        localDaemonGeneration = nil
        localDaemonPID = nil
        daemonIdentityEpoch &+= 1
        daemonPIDLookupDue = true
        refreshTask = Task { [weak self] in
            guard let self else { return }
            defer {
                if connectionGeneration == generation {
                    refreshTask = nil
                }
            }
            do {
                if replacingExistingDaemon {
                    try await daemon.replaceRunningDaemon(client: client)
                    daemonReplacements &+= 1
                } else {
                    try await daemon.ensureRunning(client: client)
                }
                guard connectionGeneration == generation else { return }
                if connectionState != .connected { connectionState = .connected }
                await refresh(ifGeneration: generation)
                // The Inbox badge and sidebar counts are derived from the
                // operator mailbox. Load it once after connecting so they are
                // correct before the Inbox editor is ever opened; later
                // changes arrive through per-host mailbox revision events.
                Task { [weak self] in await self?.refreshOperatorInbox(force: true) }
                Task { [weak self] in await self?.loadAllWorkOptions() }
                // The limit policy decides whether a capped agent needs the
                // person, so the rules are read up front, not on first
                // visit to Settings.
                Task { [weak self] in
                    guard let self else { return }
                    await AutomationStore.shared.refreshRules(model: self)
                await swaps.refreshHealthIfStale()
                }
                async let events: Void = runFleetSubscription(ifGeneration: generation)
                async let askEvents: Void = runAskSubscription(ifGeneration: generation)
                async let pipelineEvents: Void = runPipelineSubscription(ifGeneration: generation)
                async let reconciliation: Void = runReconciliation(ifGeneration: generation)
                _ = await (events, askEvents, pipelineEvents, reconciliation)
            } catch is CancellationError {
                return
            } catch let error as IncompatibleTenddError {
                guard connectionGeneration == generation else { return }
                TendLog.app.error(
                    "incompatible daemon: \(error.localizedDescription, privacy: .public)"
                )
                connectionState = .upgradeRequired(error.localizedDescription)
            } catch {
                guard connectionGeneration == generation else { return }
                TendLog.app.error(
                    "connection failed: \(error.localizedDescription, privacy: .public)"
                )
                connectionState = .failed(error.localizedDescription)
            }
        }
    }

    /// Records which daemon answered a successful `hello`. A boot id names
    /// the process outright; without one the socket owner's pid stands in,
    /// looked up only when a connection or disconnect makes it stale.
    private func adoptDaemonHello(_ hello: TendDaemonHello) {
        if localDaemonGeneration != hello.generation { localDaemonGeneration = hello.generation }
        if let bootID = hello.bootID {
            if localDaemonBootID != bootID { localDaemonBootID = bootID }
            if localDaemonLacksBootID { localDaemonLacksBootID = false }
            if localDaemonPID != nil { localDaemonPID = nil }
            daemonPIDLookupDue = false
        } else {
            if localDaemonBootID != nil { localDaemonBootID = nil }
            if !localDaemonLacksBootID { localDaemonLacksBootID = true }
            if daemonPIDLookupDue {
                daemonPIDLookupDue = false
                lookUpLocalDaemonPID()
            }
        }
        TendConfigStore.shared.observeDaemon(localDaemonIdentity)
    }

    /// Which process owns the socket now. Concurrent requests coalesce into
    /// one more lookup; `lsof` is bounded by `DaemonSocketOwner.lookupTimeout`.
    /// Best effort: a failed lookup leaves the pid unknown, which the restart
    /// bar treats as "could still be the same daemon".
    private func lookUpLocalDaemonPID() {
        guard daemonPIDLookupTask == nil else {
            daemonPIDLookupAgain = true
            return
        }
        daemonPIDLookupTask = Task { [weak self] in
            guard let self else { return }
            repeat {
                daemonPIDLookupAgain = false
                let epoch = daemonIdentityEpoch
                let owner = try? await DaemonSocketOwner.find(socketPath: client.socketPath)
                if daemonIdentityEpoch == epoch, localDaemonLacksBootID,
                   localDaemonPID != owner?.pid {
                    localDaemonPID = owner?.pid
                    TendConfigStore.shared.observeDaemon(localDaemonIdentity)
                }
            } while daemonPIDLookupAgain
            daemonPIDLookupTask = nil
        }
    }

    /// The daemon a just-finished config write must be anchored to — the
    /// one whose restart applies it. Never the cached identity from before
    /// the write: tendd may have been replaced since the last hello.
    ///
    /// A write answered with a boot id names its daemon outright. Without
    /// one (an older tendd) a fresh hello and a fresh pid lookup stand in;
    /// a restart racing them only anchors to the newer daemon, which keeps
    /// the bar for one extra restart and never dismisses an unapplied save.
    func daemonIdentityAfterWrite(servedBy bootID: String?) async -> TendDaemonIdentity {
        daemonIdentityEpoch &+= 1
        if let bootID {
            let sameDaemon = localDaemonBootID == bootID
            adoptDaemonHello(TendDaemonHello(
                bootID: bootID,
                generation: sameDaemon ? localDaemonGeneration : nil
            ))
            return localDaemonIdentity
        }
        let epoch = daemonIdentityEpoch
        localDaemonBootID = nil
        localDaemonLacksBootID = false
        localDaemonGeneration = nil
        localDaemonPID = nil
        daemonPIDLookupDue = true
        if let hello = try? await client.hello(), daemonIdentityEpoch == epoch {
            adoptDaemonHello(hello)
        }
        return localDaemonIdentity
    }

    func refresh() async {
        await refresh(ifGeneration: nil)
    }

    /// Callers always observe a refresh that started after they asked: one
    /// that finds another refresh running waits for the single follow-up
    /// refresh rather than returning with stale state.
    private func refresh(ifGeneration generation: UInt64?, light: Bool = false) async {
        guard !refreshInFlight else {
            await withCheckedContinuation { continuation in
                var pending = pendingFullRefresh ?? PendingFullRefresh(generation: generation, light: light)
                pending.merge(generation: generation, light: light)
                pending.waiters.append(continuation)
                pendingFullRefresh = pending
            }
            return
        }
        refreshInFlight = true
        await performFullRefresh(ifGeneration: generation, light: light)
        releaseRefreshSlot()
    }

    /// Frees the refresh slot, or hands it straight to the coalesced follow-up
    /// refresh when one was requested while it was held.
    private func releaseRefreshSlot() {
        guard let pending = pendingFullRefresh else {
            refreshInFlight = false
            return
        }
        pendingFullRefresh = nil
        // The slot stays held, so nothing can slip in between.
        Task { [weak self] in
            if let self {
                await performFullRefresh(ifGeneration: pending.generation, light: pending.light)
                releaseRefreshSlot()
            }
            for waiter in pending.waiters { waiter.resume() }
        }
    }

    /// `light`: a reconciliation turn. Reads that a live push stream already
    /// carries are skipped (the Ask history alone can be over a megabyte);
    /// each stream re-reads once whenever it (re)connects, so a gap is never
    /// left to this loop.
    private func performFullRefresh(ifGeneration generation: UInt64?, light: Bool = false) async {
        do {
            let epoch = daemonIdentityEpoch
            let hello = try await client.hello()
            let supportsCheckedAskSend = await client.supports(TendIPCClient.askCheckedSendCapability)
            if daemonIdentityEpoch == epoch, generation == nil || connectionGeneration == generation {
                adoptDaemonHello(hello)
            }
            let skips = TendStreamedReads(
                light: light, fleet: fleetDeltasLive && !fleetStale
                    && Date().timeIntervalSince(lastFullFleetRead) < Self.fleetSafetyRead,
                ask: askStreamLive, pipeline: pipelineStreamLive)
            if skips.fleet { TendPerf.count("reconcile.skip.fleet") }
            if skips.ask { TendPerf.count("reconcile.skip.ask") }
            let askToken = skips.ask ? nil : askFence.begin()
            let pipelineToken = skips.pipeline ? nil : pipelineFence.begin()
            async let sessionsRequest = client.listSessions()
            async let pipelineRequest: [TendPipelineRun]? = skips.pipeline ? nil : client.listPipelineRuns()
            async let executionRequest: (snapshot: TendExecutionSnapshot, revisions: [String: UInt64])? =
                skips.fleet ? nil : client.fleetState()
            async let askEntriesRequest = skips.ask ? nil : try? client.listAskEntries()
            async let askConversationsRequest = skips.ask ? nil : try? client.listAskConversations()
            async let askAgentRequest = try? client.selectedAskAgent()
            async let askStatusRequest = try? client.askStatus()
            let (
                listedSessions,
                listedRuns,
                listedExecution,
                listedAskEntries,
                listedAskConversations,
                selectedAskAgent,
                listedAskStatus
            ) = try await (
                sessionsRequest,
                pipelineRequest,
                executionRequest,
                askEntriesRequest,
                askConversationsRequest,
                askAgentRequest,
                askStatusRequest
            )
            let updated = listedSessions
                .sorted { lhs, rhs in
                    if lhs.exited != rhs.exited { return !lhs.exited }
                    return (lhs.displayName ?? lhs.id) < (rhs.displayName ?? rhs.id)
                }
            if let generation, connectionGeneration != generation { return }
            // A stream-asked read that started after this one and already
            // applied is newer: keep it.
            let currentRuns = listedRuns.flatMap { runs in pipelineToken.flatMap { pipelineFence.adopt($0) ? runs : nil } }
            let sortedRuns = currentRuns?.sorted {
                if $0.identity.workspaceID != $1.identity.workspaceID {
                    return $0.identity.workspaceID < $1.identity.workspaceID
                }
                return $0.identity.workID < $1.identity.workID
            }
            let sessionsChanged = sessions != updated
            let runsChanged = sortedRuns.map { pipelineRuns != $0 } ?? false
            let executionChanged = listedExecution.map { !executionSnapshot.hasSameSource(as: $0.snapshot) } ?? false
            if sessionsChanged { sessions = updated }
            if runsChanged, let sortedRuns { pipelineRuns = sortedRuns }
            if let listedExecution {
                if executionChanged { executionSnapshot = listedExecution.snapshot }
                adoptFullFleetRead(revisions: listedExecution.revisions)
            }
            // Caught up, unless a stream-asked read is still to run (its
            // failure must keep reconciliation reading).
            let askRead = listedAskEntries != nil && listedAskConversations != nil
            if sortedRuns != nil, !pipelineRefreshPending, pipelineEventRefreshTask == nil { pipelineDirty = false }
            if runsChanged || executionChanged || Date().timeIntervalSince(projectionBuiltAt) >= 15 {
                await rebuildWorkspaceProjections()
            }
            if let generation, connectionGeneration != generation { return }
            if listedExecution != nil, !hasLoadedAgents { hasLoadedAgents = true }
            // Checked here, after the awaits above, where it is applied.
            let askCurrent = askToken.map { askFence.adopt($0) } ?? false
            if askCurrent, askRead, !askRefreshPending, askEventRefreshTask == nil { askDirty = false }
            if askCurrent, let listedAskEntries, askEntries != listedAskEntries {
                askEntries = listedAskEntries
            }
            if askCurrent, let listedAskConversations {
                if askConversations != listedAskConversations.conversations {
                    askConversations = listedAskConversations.conversations
                }
                if activeAskConversationID != listedAskConversations.active?.id {
                    activeAskConversationID = listedAskConversations.active?.id
                }
            }
            if let selectedAskAgent, askAgent != selectedAskAgent { askAgent = selectedAskAgent }
            if let listedAskStatus {
                if askEnabled != listedAskStatus.enabled { askEnabled = listedAskStatus.enabled }
                if listedAskStatus.enabled { askConfigurationPendingReload = false }
            }
            askRuntimeID = listedAskStatus?.runtimeID
            checkedAskSendObserved = checkedAskSendObserved || askRuntimeID != nil
                || supportsCheckedAskSend
            let needsStatus = askRuntimeID == nil && checkedAskSendObserved
            if askNeedsRuntimeStatus != needsStatus { askNeedsRuntimeStatus = needsStatus }
            // A successful reply without a runtime id is an older host, not
            // a failed status read. Waiting cannot supply that field.
            let hostNeedsUpdate = needsStatus && listedAskStatus != nil
            if askHostNeedsUpdate != hostNeedsUpdate { askHostNeedsUpdate = hostNeedsUpdate }
            let reportedMode = askRuntimeID == nil ? nil : listedAskStatus?.permissionMode
            if askPermissionMode != reportedMode { askPermissionMode = reportedMode }
            if Date().timeIntervalSince(lastInboxRefresh) >= 60,
               !isRefreshingInbox {
                Task { [weak self] in await self?.refreshOperatorInbox() }
            }
            if sessionsChanged || runsChanged || executionChanged {
                reconcileWatchSelection()
                workspaceRevision &+= 1
                reconcileSelection()
            }
            if connectionState != .connected { connectionState = .connected }
        } catch is CancellationError {
            return
        } catch {
            if let generation, connectionGeneration != generation { return }
            daemonPIDLookupDue = true
            TendLog.app.error(
                "refresh failed: \(error.localizedDescription, privacy: .public)"
            )
            if let error = error as? TendIPCError {
                switch error {
                case .server, .incompatibleProtocol:
                    connectionState = .upgradeRequired(error.localizedDescription)
                default:
                    connectionState = .failed(error.localizedDescription)
                }
            } else {
                connectionState = .failed(error.localizedDescription)
            }
        }
    }

    /// Push is the primary freshness path. A compact Fleet event only wakes
    /// one coalesced snapshot fetch; bursts are capped at four publishes per
    /// second and the 15-second reconciliation loop repairs disconnect/lag
    /// gaps without returning to a high-frequency poll.
    private func runFleetSubscription(ifGeneration generation: UInt64) async {
        guard await client.supports(TendIPCClient.fleetSubscribeCapability) else { return }
        let deltas = await client.supports(TendIPCClient.fleetHostRevisionsCapability)
        while !Task.isCancelled, connectionGeneration == generation {
            do {
                // The stream's own hello says which daemon serves the socket
                // as soon as each (re)connect is acknowledged, even when
                // that daemon then stays quiet.
                let epoch = daemonIdentityEpoch
                let stream = fleetStreamOpened()
                defer { fleetStreamEnded(stream) }
                let updates = try await client.fleetUpdates(onReady: { [weak self] hello in
                    Task { @MainActor [weak self] in
                        guard let self, self.connectionGeneration == generation,
                              self.daemonIdentityEpoch == epoch else { return }
                        self.fleetStreamHello(hello, attempt: stream)
                        guard self.liveFleetStream == stream else { return }
                        // Whatever changed before the stream was acknowledged
                        // is in one fresh read of the whole Fleet.
                        self.fleetStreamConnected(deltas: deltas)
                        self.scheduleFleetRefresh(ifGeneration: generation)
                    }
                })
                for try await update in updates {
                    guard !Task.isCancelled, connectionGeneration == generation else { return }
                    if update.mailboxRevision != nil {
                        if mailboxRevisions[update.host] != update.mailboxRevision {
                            mailboxRevisions[update.host] = update.mailboxRevision
                        }
                        scheduleInboxRefresh(host: update.host, ifGeneration: generation)
                    } else if fleetUpdateNeedsRead(update) {
                        scheduleFleetRefresh(ifGeneration: generation)
                    }
                }
                resetFleetDeltas()
            } catch is CancellationError {
                return
            } catch {
                guard connectionGeneration == generation else { return }
                resetFleetDeltas()
                // The stream broke: the daemon may have been replaced
                // without a refresh ever failing.
                daemonPIDLookupDue = true
                TendLog.app.warning(
                    "Fleet invalidation stream reconnecting: \(error.localizedDescription, privacy: .public)"
                )
            }
            try? await Task.sleep(for: .seconds(1))
        }
    }

    private func runReconciliation(ifGeneration generation: UInt64) async {
        // A read failure is never replayed by the IPC layer, so a tendd
        // restart always lands as `.failed` and this loop is what clears it.
        // tendd re-execs in well under a second, so poll quickly at first —
        // then back off to the steady-state period, because a daemon that is
        // genuinely down should not be probed eighty times a minute.
        var pollsWhileDisconnected = 0
        while !Task.isCancelled, connectionGeneration == generation {
            let delay: Duration
            if isDisconnected {
                delay = .milliseconds(min(15_000, 750 << min(pollsWhileDisconnected, 5)))
                pollsWhileDisconnected += 1
            } else {
                delay = .seconds(15)
                pollsWhileDisconnected = 0
            }
            do {
                try await Task.sleep(for: delay)
            } catch {
                return
            }
            if reconciliationDue(at: Date()) {
                lastReconciliation = Date()
                TendPerf.count("reconcile.run")
                await refresh(ifGeneration: generation, light: true)
            }
            // Automation rules and the swaps they start have no push: they
            // keep the 15 s period, since limit coverage decides which caps
            // need the person.
            if !isDisconnected {
                await AutomationStore.shared.refreshRules(model: self)
                await swaps.refreshHealthIfStale()
            }
        }
    }

    /// The Fleet push stream is connected; while it is, it carries every
    /// change and reconciliation only repairs gaps.
    var fleetStreamLive: Bool { liveFleetStream != nil }
    /// The newest stream attempt, and the one whose hello arrived. A late
    /// hello of an ended attempt, or the cleanup of an old one, cannot
    /// touch a newer stream's state.
    private var fleetStreamAttempt: UInt64 = 0
    private var liveFleetStream: UInt64?

    func fleetStreamOpened() -> UInt64 {
        fleetStreamAttempt &+= 1
        liveFleetStream = nil
        return fleetStreamAttempt
    }

    @discardableResult
    func fleetStreamReady(_ attempt: UInt64) -> Bool {
        guard attempt == fleetStreamAttempt else { return false }
        liveFleetStream = attempt
        return true
    }

    /// A stream's hello: adopted only from the current attempt, so a late
    /// one cannot overwrite a newer daemon's identity.
    func fleetStreamHello(_ hello: TendDaemonHello, attempt: UInt64) {
        guard fleetStreamReady(attempt) else { return }
        adoptDaemonHello(hello)
    }

    func fleetStreamEnded(_ attempt: UInt64) {
        guard attempt == fleetStreamAttempt else { return }
        // Ends the attempt too, so its late hello is ignored.
        fleetStreamAttempt &+= 1
        liveFleetStream = nil
    }
    private var lastReconciliation = Date.distantPast
    /// With no window on screen and the push stream live, reconciliation
    /// runs this often instead of every 15 s: the menu bar and
    /// notifications follow the pushed snapshots and mailbox events, not
    /// this loop.
    static let backgroundReconciliation: TimeInterval = 60

    /// Whether this 15 s turn of the reconciliation loop should refresh.
    /// Always while disconnected, without a live push stream, or with any
    /// of the app's windows on screen.
    func reconciliationDue(at date: Date, windowOnScreen: Bool = TendAppWindows.anyOnScreen()) -> Bool {
        guard connectionState == .connected, fleetStreamLive, !windowOnScreen else { return true }
        guard date.timeIntervalSince(lastReconciliation) >= Self.backgroundReconciliation else {
            TendPerf.count("reconcile.deferred")
            return false
        }
        return true
    }

    func setConnectedForTesting() { connectionState = .connected }
    func adoptFleetRevisionsForTesting(_ revisions: [String: UInt64]) { adoptFullFleetRead(revisions: revisions) }
    /// Which reads a reconciliation turn would leave to live streams.
    var streamedReadsForTesting: TendStreamedReads {
        TendStreamedReads(light: true, fleet: fleetDeltasLive, ask: askStreamLive, pipeline: pipelineStreamLive)
    }
    func refreshAskForTesting() async { await refreshAskState(ifGeneration: connectionGeneration) }
    func refreshFleetForTesting() async { await refreshFleetState(ifGeneration: connectionGeneration) }
    func askStreamForTesting(ready: Bool, dirty: Bool) {
        let attempt = askStream.opened()
        if ready { _ = askStream.ready(attempt) }
        askDirty = dirty
    }
    func markReconciledForTesting(at date: Date) { lastReconciliation = date }

    private var isDisconnected: Bool {
        if case .failed = connectionState { return true }
        return false
    }

    private func runAskSubscription(ifGeneration generation: UInt64) async {
        askUsesSnapshots = false
        guard await client.supports(TendIPCClient.askSubscribeCapability) else { return }
        while !Task.isCancelled, connectionGeneration == generation {
            do {
                let attempt = askStream.opened()
                defer { askStream.ended(attempt) }
                let updates = try await client.askUpdates(onReady: { [weak self] _ in
                    Task { @MainActor [weak self] in
                        guard let self, self.connectionGeneration == generation,
                              self.askStream.ready(attempt) else { return }
                        // Reconciliation leaves Ask to the stream from now
                        // on; one read covers what changed before the ack.
                        self.scheduleAskRefresh(ifGeneration: generation)
                    }
                })
                for try await _ in updates {
                    guard connectionGeneration == generation else { return }
                    scheduleAskRefresh(ifGeneration: generation)
                }
            } catch is CancellationError {
                return
            } catch {
                guard connectionGeneration == generation else { return }
                if TendAskSubscriptionPolicy.usesSnapshots(error) {
                    askUsesSnapshots = true
                    return // Regular reconciliation reads shared history; do not retry an unsupported stream.
                }
                TendLog.app.warning(
                    "Ask invalidation stream reconnecting: \(error.localizedDescription, privacy: .public)"
                )
            }
            try? await Task.sleep(for: .seconds(1))
        }
    }

    private func runPipelineSubscription(ifGeneration generation: UInt64) async {
        guard await client.supports(TendIPCClient.pipelineSubscribeCapability) else { return }
        while !Task.isCancelled, connectionGeneration == generation {
            do {
                let attempt = pipelineStream.opened()
                defer { pipelineStream.ended(attempt) }
                let updates = try await client.pipelineUpdates(onReady: { [weak self] _ in
                    Task { @MainActor [weak self] in
                        guard let self, self.connectionGeneration == generation,
                              self.pipelineStream.ready(attempt) else { return }
                        self.schedulePipelineRefresh(ifGeneration: generation)
                    }
                })
                for try await _ in updates {
                    guard connectionGeneration == generation else { return }
                    schedulePipelineRefresh(ifGeneration: generation)
                }
            } catch is CancellationError {
                return
            } catch {
                guard connectionGeneration == generation else { return }
                TendLog.app.warning(
                    "Pipeline invalidation stream reconnecting: \(error.localizedDescription, privacy: .public)"
                )
            }
            try? await Task.sleep(for: .seconds(1))
        }
    }

    private func scheduleAskRefresh(ifGeneration generation: UInt64) {
        askRefreshPending = true
        askDirty = true
        guard askEventRefreshTask == nil else { return }
        askEventRefreshTask = Task { [weak self] in
            guard let self else { return }
            defer { askEventRefreshTask = nil }
            while !Task.isCancelled,
                  connectionGeneration == generation,
                  askRefreshPending {
                askRefreshPending = false
                try? await Task.sleep(for: .milliseconds(75))
                await refreshAskState(ifGeneration: generation)
            }
        }
    }

    private func schedulePipelineRefresh(ifGeneration generation: UInt64) {
        pipelineRefreshPending = true
        pipelineDirty = true
        guard pipelineEventRefreshTask == nil else { return }
        pipelineEventRefreshTask = Task { [weak self] in
            guard let self else { return }
            defer { pipelineEventRefreshTask = nil }
            while !Task.isCancelled,
                  connectionGeneration == generation,
                  pipelineRefreshPending {
                pipelineRefreshPending = false
                try? await Task.sleep(for: .milliseconds(75))
                await refreshPipelineState(ifGeneration: generation)
            }
        }
    }

    private func refreshAskState(ifGeneration generation: UInt64) async {
        do {
            let token = askFence.begin()
            async let entriesRequest = client.listAskEntries()
            async let conversationsRequest = client.listAskConversations()
            let (entries, conversations) = try await (entriesRequest, conversationsRequest)
            guard connectionGeneration == generation, askFence.adopt(token) else { return }
            // A failed read leaves it dirty, so reconciliation reads it.
            if !askRefreshPending { askDirty = false }
            if askEntries != entries { askEntries = entries }
            if askConversations != conversations.conversations {
                askConversations = conversations.conversations
            }
            if activeAskConversationID != conversations.active?.id {
                activeAskConversationID = conversations.active?.id
            }
        } catch is CancellationError {
            return
        } catch {
            TendLog.app.warning(
                "Ask event refresh failed: \(error.localizedDescription, privacy: .public)"
            )
        }
    }

    private func refreshPipelineState(ifGeneration generation: UInt64) async {
        do {
            let token = pipelineFence.begin()
            let listedRuns = try await client.listPipelineRuns().sorted {
                if $0.identity.workspaceID != $1.identity.workspaceID {
                    return $0.identity.workspaceID < $1.identity.workspaceID
                }
                return $0.identity.workID < $1.identity.workID
            }
            guard connectionGeneration == generation, pipelineFence.adopt(token) else { return }
            if !pipelineRefreshPending { pipelineDirty = false }
            guard pipelineRuns != listedRuns else { return }
            pipelineRuns = listedRuns
            await rebuildWorkspaceProjections()
            guard connectionGeneration == generation else { return }
            workspaceRevision &+= 1
            reconcileSelection()
        } catch is CancellationError {
            return
        } catch {
            TendLog.app.warning(
                "Pipeline event refresh failed: \(error.localizedDescription, privacy: .public)"
            )
        }
    }

    private func scheduleFleetRefresh(ifGeneration generation: UInt64) {
        fleetRefreshPending = true
        guard fleetRefreshTask == nil else { return }
        fleetRefreshTask = Task { [weak self] in
            guard let self else { return }
            defer { fleetRefreshTask = nil }
            try? await Task.sleep(for: .milliseconds(75))
            while !Task.isCancelled,
                  connectionGeneration == generation,
                  fleetRefreshPending {
                fleetRefreshPending = false
                let remaining = 0.25 - Date().timeIntervalSince(lastFleetRefresh)
                if remaining > 0 {
                    try? await Task.sleep(for: .seconds(remaining))
                }
                await refreshFleetState(ifGeneration: generation)
            }
        }
    }

    // Invalidations revalidate; only an explicit refresh needs the full snapshot.
    func scheduleInboxRefresh(host: String, ifGeneration generation: UInt64) {
        pendingInboxHosts.insert(host)
        guard inboxEventTask == nil else { return }
        inboxEventTask = Task { [weak self] in
            guard let self else { return }
            defer { inboxEventTask = nil }
            try? await Task.sleep(for: .milliseconds(125))
            while !Task.isCancelled,
                  connectionGeneration == generation,
                  !pendingInboxHosts.isEmpty {
                let hosts = pendingInboxHosts
                pendingInboxHosts.removeAll()
                if isRefreshingInbox {
                    pendingInboxHosts.formUnion(hosts)
                    try? await Task.sleep(for: .milliseconds(200))
                    continue
                }
                await refreshOperatorInbox(force: false, hostAliases: hosts)
            }
        }
    }

    private func resetFleetDeltas() {
        fleetStamps.reset()
    }

    /// A Fleet stream was acknowledged: read the whole Fleet once, then
    /// follow single hosts when the daemon stamps them.
    func fleetStreamConnected(deltas: Bool) {
        fleetStamps.connected(deltas: deltas)
    }

    /// Whether a (non-mailbox) Fleet update needs a read; notes what to read.
    func fleetUpdateNeedsRead(_ update: TendFleetUpdate) -> Bool {
        let needs = fleetStamps.needsRead(update)
        if !needs { TendPerf.count("fleet.event.current") }
        return needs
    }

    private func adoptFullFleetRead(revisions: [String: UInt64]) {
        fleetStamps.committed(full: true, revisions: revisions)
        lastFullFleetRead = Date()
        fleetStale = false
    }

    private func refreshFleetState(ifGeneration generation: UInt64) async {
        guard connectionGeneration == generation else { return }
        guard !refreshInFlight else {
            fleetRefreshPending = true
            try? await Task.sleep(for: .milliseconds(100))
            return
        }
        guard let read = fleetStamps.take() else {
            TendPerf.count("fleet.read.skipped")
            return
        }
        refreshInFlight = true
        defer {
            lastFleetRefresh = Date()
            releaseRefreshSlot()
        }
        // Until every read below succeeded and its result is applied, what
        // this read covers is not on screen.
        var applied = false
        defer { if !applied { fleetStamps.failed(read) } }
        do {
            // Native sessions live on this Mac's daemon: a remote host's
            // change cannot move them.
            let readsSessions = read.full || read.hosts.contains { alias in
                executionSnapshot.hosts.first { $0.alias == alias }?.local ?? true
            }
            async let sessionsRequest: [TendSession]? = readsSessions ? client.listSessions() : nil
            let listedHosts: [TendFleetHost]
            let revisions: [String: UInt64]
            if read.full {
                TendPerf.count("fleet.read.full")
                let state = try await client.fleetState()
                listedHosts = state.snapshot.hosts
                revisions = state.revisions
            } else {
                TendPerf.count("fleet.read.hosts")
                guard let partial = try await client.fleetHosts(read.hosts) else {
                    fleetStamps.needFullRead()
                    fleetRefreshPending = true
                    return
                }
                switch TendFleetDelta.merge(partial.hosts, requested: read.hosts, into: executionSnapshot.hosts) {
                case .merged(let hosts):
                    listedHosts = hosts
                    revisions = partial.revisions
                case .needsFullRead:
                    // A host arrived or left: the whole Fleet, in order.
                    fleetStamps.needFullRead()
                    fleetRefreshPending = true
                    return
                }
            }
            let listedSessions = try await sessionsRequest
            guard connectionGeneration == generation else { return }
            var sessionsChanged = false
            if let listedSessions {
                let sortedSessions = listedSessions.sorted { lhs, rhs in
                    if lhs.exited != rhs.exited { return !lhs.exited }
                    return (lhs.displayName ?? lhs.id) < (rhs.displayName ?? rhs.id)
                }
                sessionsChanged = sessions != sortedSessions
                if sessionsChanged { sessions = sortedSessions }
            }
            let executionChanged = listedHosts != executionSnapshot.hosts
            if executionChanged {
                executionSnapshot = TendExecutionSnapshot(hosts: listedHosts)
            }
            // The snapshot and the stamps it was read at go on screen together.
            applied = true
            if read.full {
                adoptFullFleetRead(revisions: revisions)
            } else {
                fleetStamps.committed(full: false, revisions: revisions)
            }
            if executionChanged { await rebuildWorkspaceProjections() }
            guard connectionGeneration == generation else { return }
            if sessionsChanged || executionChanged {
                reconcileWatchSelection()
                workspaceRevision &+= 1
                reconcileSelection()
            }
            if connectionState != .connected { connectionState = .connected }
        } catch is CancellationError {
            return
        } catch {
            fleetStale = true
            TendLog.app.warning(
                "Fleet event refresh failed: \(error.localizedDescription, privacy: .public)"
            )
        }
    }

    private func rebuildWorkspaceProjections() async {
        await workspaceProjector.refresh(build: { [self] in
            let connection = connectionGeneration
            let snapshot = executionSnapshot, runs = pipelineRuns
            let published = (agents: hostedAgents, groups: workGroups, works: homeWorks)
            let board = homeBoard.latestWorks, askers = hostedAgentIndex.askers
            let now = Date()
            TendPerf.count("projection.built")
            return await Task.detached(priority: .userInitiated) {
                let agents = FleetBoard.homeAgents(snapshot, now: now)
                let groups = snapshot.workGroups(pipelineRuns: runs)
                var projection = TendWorkspaceProjection(agents: agents, index: TendHostedAgentIndex(agents), groups: groups,
                    works: FleetBoard.works(groups: groups, agents: agents, now: now),
                    builtAt: now, connection: connection)
                projection.changed = projection.changes(
                    fromAgents: published.agents, groups: published.groups, works: published.works,
                    board: board, askers: askers
                )
                return projection
            }.value
        }, publish: { [weak self] result in
            guard let self, result.connection == connectionGeneration else { return }
            projectionBuiltAt = result.builtAt
            // The comparison ran against what was published when the build
            // started; nothing else publishes these, so it still holds.
            guard !result.changed.isEmpty else { return }
            TendPerf.count("projection.published")
            if result.changed.contains(.agents) {
                hostedAgentIndex = result.index
                hostedAgentsRevision &+= 1
                hostedAgents = result.agents
            }
            if result.changed.contains(.groups) { workGroups = result.groups }
            if result.changed.contains(.works) { homeWorks = result.works }
            if result.changed.contains(.askers) {
                askersRevision &+= 1
                homeBoard.decisionsChanged()
            }
            if result.changed.contains(.board) { homeBoard.setWorks(result.works) }
        })
    }

    func createShell() {
        createShell(typing: nil)
    }

    /// A new shell tab with `text` typed at its prompt but not run: the
    /// operator reads it and presses Return (the Welcome guide's install
    /// commands).
    func createShell(typing text: String?) {
        guard isConnected, !isCreatingSession else { return }
        isCreatingSession = true
        Task {
            defer { isCreatingSession = false }
            do {
                let environment = ProcessInfo.processInfo.environment
                let shell = environment["SHELL"].flatMap { $0.isEmpty ? nil : $0 } ?? "/bin/zsh"
                let cwd = FileManager.default.homeDirectoryForCurrentUser.path
                var terminalEnvironment = environment
                terminalEnvironment["TERM"] = "xterm-256color"
                terminalEnvironment["COLORTERM"] = "truecolor"
                terminalEnvironment["TERM_PROGRAM"] = "Tend"
                terminalEnvironment["TERM_PROGRAM_VERSION"] = Bundle.main
                    .object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
                    ?? "development"
                terminalEnvironment["SHELL"] = shell
                if terminalEnvironment["LANG"]?.isEmpty != false {
                    terminalEnvironment["LANG"] = "en_US.UTF-8"
                }
                if terminalEnvironment["LC_ALL"]?.isEmpty != false,
                   terminalEnvironment["LC_CTYPE"]?.isEmpty != false {
                    terminalEnvironment["LC_CTYPE"] = "en_US.UTF-8"
                }
                let session = try await client.spawnShell(
                    command: shell,
                    cwd: cwd,
                    name: "Tend Shell \(shellNumber)",
                    environment: terminalEnvironment
                )
                shellNumber += 1
                registerSpawnedSession(session)
                await refresh()
                if let text, !text.isEmpty {
                    // Give the shell a moment to draw its prompt so the
                    // text lands after it rather than above it.
                    try? await Task.sleep(for: .milliseconds(600))
                    do {
                        try await client.writeSession(id: session.id, bytes: Data(text.utf8))
                    } catch {
                        TendLog.app.warning(
                            "typing into the new shell failed: \(error.localizedDescription, privacy: .public)"
                        )
                    }
                }
            } catch {
                TendLog.app.error(
                    "session creation failed: \(error.localizedDescription, privacy: .public)"
                )
                connectionState = .failed(error.localizedDescription)
            }
        }
    }

    /// Opens the template manager over Start Work, which stays open with
    /// its form; a template's Start button returns to it (see
    /// `presentWorkStart`).
    func presentTemplates() {
        isPresentingTemplates = true
    }

    func presentStartTask() {
        guard !isPresentingWorkStart else { return }
        workStartPreselectedPipeline = nil
        workStartPreselectedHost = nil
        workStartUsesTeam = false
        isPresentingWorkStart = true
    }

    func presentWorkStart(pipeline: String? = nil, host: String? = nil) {
        if isPresentingWorkStart && isPresentingTemplates {
            // Chosen in the template manager over an open Start Work: close
            // the manager and choose that template in the kept form.
            workStartTemplateChoice = TendTemplateChoice(pipeline: pipeline)
            isPresentingTemplates = false
            return
        }
        workStartError = nil
        workStartStatus = nil
        workStartPlan = nil
        workStartPreselectedPipeline = pipeline
        workStartPreselectedHost = host
        workStartUsesTeam = true
        isPresentingWorkStart = true
        Task { [weak self] in await self?.loadWorkOptions(host: host) }
    }

    /// Alias of the local fleet host, or "local" before the snapshot arrives.
    var localHostAlias: String {
        fleetHosts.first(where: \.local)?.alias ?? "local"
    }

    func isLocalHost(_ alias: String?) -> Bool {
        guard let alias, !alias.isEmpty else { return true }
        return fleetHosts.first { $0.alias == alias }?.local ?? (alias == "local")
    }

    /// Hosts that can start Work: the local host plus control-mode hosts.
    /// A host the operator disabled stays out: it is never contacted, so
    /// offering it would only produce "not configured or is disabled".
    var workCapableHosts: [TendFleetHost] { Self.workCapable(fleetHosts) }

    nonisolated static func workCapable(_ hosts: [TendFleetHost]) -> [TendFleetHost] {
        hosts.filter { $0.local || ($0.mode == "control" && $0.state != "disabled") }
            .sorted { left, right in
                if left.local != right.local { return left.local }
                return left.alias.localizedStandardCompare(right.alias) == .orderedAscending
            }
    }

    /// Work options for a host: the local copy for the local host, else the
    /// per-host cache.
    func workOptions(for host: String?) -> TendWorkOptions? {
        isLocalHost(host) ? workOptions : workOptionsByHost[host ?? ""]
    }

    func workOptionsError(for host: String?) -> String? {
        isLocalHost(host) ? workOptionsError : workOptionsErrorsByHost[host ?? ""]
    }

    /// Runs one allowlisted `tend work …` subcommand and returns its stdout.
    /// The daemon path (`work_command`) reaches fleet hosts; an older daemon
    /// without it still serves the local host through the bundled CLI.
    func runWorkCommand(
        host: String?,
        arguments: [String],
        stdin: String? = nil
    ) async throws -> String {
        let local = isLocalHost(host)
        if await client.supports(TendIPCClient.workCommandCapability) {
            let output = try await client.workCommand(
                host: local ? nil : host,
                arguments: arguments,
                stdin: stdin
            )
            guard output.exitCode == 0 else {
                let detail = output.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
                let command = arguments.prefix(3).joined(separator: " ")
                throw TendIPCError.server(
                    detail.isEmpty
                        ? String(localized: "tend \(command) exited with \(output.exitCode)")
                        : detail
                )
            }
            return output.stdout
        }
        guard local else {
            let target = host ?? String(localized: "a remote host")
            throw TendIPCError.server(
                String(localized: "Running Work commands on \(target) needs the updated tendd; choose Use Bundled tendd or restart it")
            )
        }
        return try await Self.runBundledTend(
            arguments: arguments,
            socketPath: client.socketPath,
            input: stdin
        )
    }

    func fetchWorkOptions(host: String?) async throws -> TendWorkOptions {
        let output = try await runWorkCommand(host: host, arguments: ["work", "options", "--json"])
        return try TendWorkOptions.decode(Data(output.utf8))
    }

    /// Reads routes, pipelines, message skills, and presets for one host
    /// through the canonical CLI so the Start Work form and the Command
    /// Center can offer real choices. The config file on that host is the
    /// source of truth, so this is a fresh read every time.
    @discardableResult
    func loadWorkOptions(host: String? = nil) async -> TendWorkOptions? {
        let local = isLocalHost(host)
        if local {
            guard !isLoadingWorkOptions else { return nil }
            isLoadingWorkOptions = true
        }
        defer { if local { isLoadingWorkOptions = false } }
        supportsHostWorkCommands = await client.supports(TendIPCClient.workCommandCapability)
        do {
            let decoded = try await fetchWorkOptions(host: host)
            if local {
                if workOptions != decoded { workOptions = decoded }
                workOptionsError = nil
            } else if let host {
                if workOptionsByHost[host] != decoded { workOptionsByHost[host] = decoded }
                workOptionsErrorsByHost[host] = nil
            }
            return decoded
        } catch {
            TendLog.app.warning(
                "work options unavailable on \(host ?? "local", privacy: .public): \(error.localizedDescription, privacy: .public)"
            )
            if local {
                workOptionsError = error.localizedDescription
            } else if let host {
                workOptionsErrorsByHost[host] = error.localizedDescription
            }
            return nil
        }
    }

    /// Writes one of tend's built-in pipeline presets into a host's config
    /// through the canonical CLI (`tend work preset apply`). A catch-all
    /// route is added only when that config has no route yet, so an existing
    /// routing table is never reordered from the app.
    func applyWorkPreset(_ name: String, host: String? = nil) async -> Bool {
        guard !isApplyingWorkPreset else { return false }
        isApplyingWorkPreset = true
        defer { isApplyingWorkPreset = false }
        var arguments = ["work", "preset", "apply", name, "--json"]
        if workOptions(for: host)?.routes.isEmpty ?? true {
            arguments += ["--route", ".*"]
        }
        do {
            _ = try await runWorkCommand(host: host, arguments: arguments)
            setWorkOptionsError(nil, host: host)
            workStartError = nil
            await loadWorkOptions(host: host)
            return true
        } catch {
            TendLog.app.error(
                "work preset apply failed: \(error.localizedDescription, privacy: .public)"
            )
            setWorkOptionsError(error.localizedDescription, host: host)
            return false
        }
    }

    /// Loads the local library and every control host's options together,
    /// so sync badges and per-host routes are ready in one pass.
    func loadAllWorkOptions() async {
        await loadWorkOptions(host: nil)
        let hosts = workCapableHosts.filter { !$0.local }.map(\.alias)
        guard !hosts.isEmpty else { return }
        // One child task per host: each awaits its own remote command, so
        // the reads overlap instead of running host after host.
        let reads = hosts.map { host in
            Task { @MainActor [weak self] in await self?.loadWorkOptions(host: host) }
        }
        for read in reads { await read.value }
    }

    /// Sync state of one library pipeline on every control host.
    func pipelineHostStates(for pipeline: TendWorkOptions.Pipeline) -> [TendPipelineHostState] {
        workCapableHosts.filter { !$0.local }.map { host in
            TendPipelineHostState(
                host: host.alias,
                state: .compare(library: pipeline, hostOptions: workOptionsByHost[host.alias])
            )
        }
    }

    /// Pipelines that exist on a host but not in the local library.
    var remoteOnlyPipelines: [(host: String, pipeline: TendWorkOptions.Pipeline)] {
        let local = Set(workOptions?.pipelines.map(\.name) ?? [])
        return workCapableHosts.filter { !$0.local }.flatMap { host in
            (workOptionsByHost[host.alias]?.pipelines ?? [])
                .filter { !local.contains($0.name) }
                .map { (host: host.alias, pipeline: $0) }
        }
    }

    /// Pushes the library definition of `pipeline` to every host where it is
    /// missing or differs. Pipelines are small, portable TOML; routes stay
    /// per host because they carry that host's folders.
    func syncPipeline(_ pipeline: TendWorkOptions.Pipeline, to hosts: [String]? = nil) async -> [String: String] {
        let targets = hosts ?? pipelineHostStates(for: pipeline).filter(\.needsSync).map(\.host)
        var failures: [String: String] = [:]
        let definition = TendPipelineDefinition(pipeline)
        for host in targets {
            if !(await savePipeline(definition, named: pipeline.name, host: host)) {
                failures[host] = pipelineEditorError ?? String(localized: "unknown error")
            }
        }
        pipelineEditorError = nil
        return failures
    }

    /// Syncs every library pipeline; returns per-host failures.
    func syncAllPipelines() async -> [String: String] {
        var failures: [String: String] = [:]
        for pipeline in workOptions?.pipelines ?? [] {
            for (host, error) in await syncPipeline(pipeline) {
                failures["\(host)/\(pipeline.name)"] = error
            }
        }
        return failures
    }

    private func setWorkOptionsError(_ message: String?, host: String?) {
        if isLocalHost(host) {
            workOptionsError = message
        } else if let host {
            workOptionsErrorsByHost[host] = message
        }
    }

    func presentPipelineEditor(host: String?, pipeline: TendWorkOptions.Pipeline?) {
        pipelineEditorError = nil
        pipelineEditorTarget = TendPipelineEditorTarget(
            host: isLocalHost(host) ? nil : host,
            pipeline: pipeline
        )
    }

    /// Saves an edited or new pipeline into the host's config through
    /// `tend work pipeline set <name> --from-json -`.
    func savePipeline(
        _ definition: TendPipelineDefinition,
        named name: String,
        host: String?
    ) async -> Bool {
        guard !isSavingPipeline else { return false }
        isSavingPipeline = true
        pipelineEditorError = nil
        defer { isSavingPipeline = false }
        do {
            let json = try definition.jsonString()
            _ = try await runWorkCommand(
                host: host,
                arguments: ["work", "pipeline", "set", name, "--from-json", "-", "--json"],
                stdin: json
            )
            await loadWorkOptions(host: host)
            return true
        } catch {
            TendLog.app.error("pipeline save failed: \(error.localizedDescription, privacy: .public)")
            pipelineEditorError = error.localizedDescription
            return false
        }
    }

    func removePipeline(named name: String, host: String?, force: Bool) async -> Bool {
        guard !isSavingPipeline else { return false }
        isSavingPipeline = true
        pipelineEditorError = nil
        defer { isSavingPipeline = false }
        var arguments = ["work", "pipeline", "remove", name, "--json"]
        if force { arguments.append("--force") }
        do {
            _ = try await runWorkCommand(host: host, arguments: arguments)
            await loadWorkOptions(host: host)
            return true
        } catch {
            pipelineEditorError = error.localizedDescription
            return false
        }
    }

    /// Upserts a `[[route]]` by its match text through `tend work route set`.
    func setRoute(_ route: TendWorkRouteEdit, host: String?) async -> Bool {
        var arguments = ["work", "route", "set", "--match", route.match, "--json"]
        if route.pipeline.isEmpty {
            if route.existing { arguments.append("--clear-pipeline") }
        } else {
            arguments += ["--pipeline", route.pipeline]
        }
        if route.workspace.isEmpty {
            if route.existing { arguments.append("--clear-workspace") }
        } else {
            arguments += ["--workspace", route.workspace]
        }
        if route.cwd.isEmpty {
            if route.existing { arguments.append("--clear-cwd") }
        } else {
            arguments += ["--cwd", route.cwd]
        }
        if let position = route.position { arguments += ["--position", String(position)] }
        do {
            _ = try await runWorkCommand(host: host, arguments: arguments)
            setWorkOptionsError(nil, host: host)
            await loadWorkOptions(host: host)
            return true
        } catch {
            setWorkOptionsError(error.localizedDescription, host: host)
            return false
        }
    }

    func removeRoute(match: String, host: String?) async -> Bool {
        do {
            _ = try await runWorkCommand(
                host: host,
                arguments: ["work", "route", "remove", "--match", match, "--json"]
            )
            setWorkOptionsError(nil, host: host)
            await loadWorkOptions(host: host)
            return true
        } catch {
            setWorkOptionsError(error.localizedDescription, host: host)
            return false
        }
    }

    func startWork(_ request: TendWorkStartRequest) async -> Bool {
        guard isConnected, !isStartingWork else { return false }
        isStartingWork = true
        workStartError = nil
        workStartPlan = nil
        workStartStatus = request.dryRun
            ? String(localized: "Building the Work plan…")
            : String(localized: "Submitting Work to tendd…")
        defer { isStartingWork = false }
        do {
            var operation = try await client.startWork(request)
            workStartStatus = operation.message
            while operation.state == .running {
                try await Task.sleep(for: .seconds(1))
                operation = try await client.workOperation(id: operation.operationID)
                workStartStatus = operation.message
            }
            guard operation.state == .succeeded else {
                workStartError = operation.message
                return false
            }
            await refresh()
            if request.dryRun || operation.result?.dryRun == true {
                // A plan is something to read, not a reason to close the
                // sheet: keep it open with the steps tendd would take.
                workStartPlan = operation.result
                workStartStatus = operation.message
                return false
            }
            if let result = operation.result {
                let identity = TendWorkIdentity(
                    workspaceID: result.workspace,
                    workID: result.work
                )
                if workGroups.contains(where: { $0.identity == identity }) {
                    select(.work(identity))
                } else {
                    select(.workBoard)
                }
            } else {
                select(.workBoard)
            }
            return true
        } catch is CancellationError {
            workStartError = String(localized: "The app stopped waiting, but tendd may still be running this Work operation.")
            return false
        } catch {
            TendLog.app.error(
                "work start failed: \(error.localizedDescription, privacy: .public)"
            )
            workStartError = error.localizedDescription
            return false
        }
    }

    /// Open the canonical interactive `tend work init` wizard inside a native
    /// Shell tab. This gives an unconfigured installation a recovery path in
    /// the app instead of leaving the user with a CLI-only error message.
    func configureWork(cwd: String?) async -> Bool {
        guard isConnected, !isCreatingSession else { return false }
        isCreatingSession = true
        workStartError = nil
        workStartStatus = String(localized: "Opening the Work pipeline setup wizard…")
        defer { isCreatingSession = false }
        do {
            let bundled = Bundle.main.bundleURL
                .appendingPathComponent("Contents", isDirectory: true)
                .appendingPathComponent("Helpers", isDirectory: true)
                .appendingPathComponent("tend")
            let hasBundledCLI = FileManager.default.isExecutableFile(atPath: bundled.path)
            let command = hasBundledCLI ? bundled.path : "/usr/bin/env"
            var arguments = ["work", "init"]
            if !hasBundledCLI { arguments.insert("tend", at: 0) }

            var environment = ProcessInfo.processInfo.environment
            environment["TEND_SOCKET"] = client.socketPath
            environment["TERM"] = "xterm-256color"
            environment["COLORTERM"] = "truecolor"
            environment["TERM_PROGRAM"] = "Tend"
            let requestedDirectory = cwd?.trimmingCharacters(in: .whitespacesAndNewlines)
            let workingDirectory = requestedDirectory.flatMap { value in
                value.isEmpty ? nil : value
            } ?? FileManager.default.homeDirectoryForCurrentUser.path
            let session = try await client.spawnShell(
                command: command,
                arguments: arguments,
                cwd: workingDirectory,
                name: "Configure Tend Work",
                environment: environment
            )
            await refresh()
            select(.shell(session.id))
            workStartStatus = nil
            return true
        } catch {
            TendLog.app.error(
                "Work configuration launch failed: \(error.localizedDescription, privacy: .public)"
            )
            workStartStatus = nil
            workStartError = error.localizedDescription
            return false
        }
    }

    func prompt(work: TendWorkGroup, text: String) async throws -> Int {
        let prompt = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !prompt.isEmpty else { return 0 }
        var sent = 0
        var failures: [String] = []
        for participant in work.participants {
            guard let pane = participant.pane else { continue }
            do {
                try await client.sendFleetPrompt(
                    host: participant.host,
                    pane: pane,
                    text: prompt
                )
                sent += 1
            } catch {
                failures.append("\(participant.host.alias)/\(pane.paneID): \(error.localizedDescription)")
            }
        }
        if sent == 0, !failures.isEmpty {
            throw TendIPCError.server(failures.joined(separator: "\n"))
        }
        if !failures.isEmpty {
            TendLog.app.warning("Work prompt partial failure: \(failures.joined(separator: "; "), privacy: .public)")
        }
        return sent
    }

    func sendAsk(prompt: String, agent: String, conversationID: String?) async -> Bool {
        let prompt = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !prompt.isEmpty, !isSendingAsk else { return false }
        let runtimeID = askRuntimeID
        isSendingAsk = true
        askError = nil
        defer { isSendingAsk = false }
        if runtimeID == nil {
            if !checkedAskSendObserved {
                checkedAskSendObserved = await client.supports(TendIPCClient.askCheckedSendCapability)
            }
            if checkedAskSendObserved {
                askError = String(localized: askHostNeedsUpdate
                    ? "Update the host serving Global Ask to use checked sends."
                    : "Waiting for Global Ask’s runtime status. Check the connection and try again.")
                return false
            }
        }
        do {
            if runtimeID == nil, askAgent != agent {
                askAgent = try await client.selectAskAgent(agent)
                let snapshot = try await client.listAskConversations()
                askConversations = snapshot.conversations
                activeAskConversationID = snapshot.active?.id
            }
            let apiKey = AskProviderStore.shared.keyForTurn(providerID: agent)
            let entry = try await client.sendAsk(
                prompt, agent: agent, apiKey: apiKey, runtimeID: runtimeID, conversationID: conversationID
            )
            askEntries.removeAll { $0.id == entry.id }
            askEntries.insert(entry, at: 0)
            if let snapshot = try? await client.listAskConversations() {
                askConversations = snapshot.conversations
                activeAskConversationID = snapshot.active?.id ?? entry.conversationID
            } else if let conversationID = entry.conversationID {
                activeAskConversationID = conversationID
            }
            return true
        } catch {
            askError = error.localizedDescription
            if error.localizedDescription.localizedCaseInsensitiveContains("ask is disabled") {
                askEnabled = false
            }
            return false
        }
    }

    func enableAsk() async {
        guard !isEnablingAsk, !askUsesSnapshots else { return }
        isEnablingAsk = true
        askError = nil
        defer { isEnablingAsk = false }
        do {
            if !askConfigurationPendingReload {
                _ = try await Self.runBundledTend(
                    arguments: [
                        "init",
                        "--component", "ask",
                        "--yes",
                        "--start-daemon=false",
                    ],
                    socketPath: client.socketPath
                )
                askConfigurationPendingReload = true
            }
            askEnabled = false
            askSettingsStatus = String(localized: "Global Ask is enabled in config. Reloading tendd applies the grant.")
            if sessions.contains(where: { !$0.exited }) {
                isConfirmingDaemonReplacement = true
            } else {
                replaceRunningDaemon()
            }
        } catch {
            askError = error.localizedDescription
        }
    }

    func selectAskAgent(_ agent: String) async {
        askError = nil
        do {
            askAgent = try await client.selectAskAgent(agent)
            let snapshot = try await client.listAskConversations()
            askConversations = snapshot.conversations
            activeAskConversationID = snapshot.active?.id
        } catch {
            askError = error.localizedDescription
        }
    }

    func selectAskConversation(_ conversationID: String) async {
        guard activeAskConversationID != conversationID else { return }
        askError = nil
        do {
            let conversation = try await client.selectAskConversation(conversationID)
            askAgent = conversation.agent
            activeAskConversationID = conversation.id
            let snapshot = try await client.listAskConversations()
            askConversations = snapshot.conversations
        } catch {
            askError = error.localizedDescription
        }
    }

    func resetAskConversation() async {
        askError = nil
        do {
            if let conversation = try await client.resetAskConversation() {
                askConversations.removeAll { $0.id == conversation.id }
                askConversations.insert(conversation, at: 0)
                activeAskConversationID = conversation.id
            } else {
                activeAskConversationID = nil
            }
        } catch {
            askError = error.localizedDescription
        }
    }

    func saveProviderKey(_ key: String, provider: TendAskProvider) -> Bool {
        askSettingsError = nil
        do {
            try TendProviderCredentialStore.save(key, for: provider)
            askSettingsStatus = String(localized: "Saved \(provider.title) key in the login Keychain. It will be passed only to the next matching Ask process.")
            return true
        } catch {
            askSettingsError = error.localizedDescription
            return false
        }
    }

    func removeProviderKey(_ provider: TendAskProvider) {
        askSettingsError = nil
        do {
            try TendProviderCredentialStore.remove(for: provider)
            askSettingsStatus = String(localized: "Removed the \(provider.title) API key. Future Ask processes will use CLI sign-in or their inherited environment.")
        } catch {
            askSettingsError = error.localizedDescription
        }
    }

    /// Opens the provider's CLI sign-in in a native shell. The executable
    /// is looked up the same way the Providers pane detects it (login-shell
    /// PATH plus the usual per-user install folders), so a CLI the pane
    /// shows as installed can always be launched from here.
    func openProviderCLI(_ provider: TendAskProvider) async {
        askSettingsError = nil
        let name = provider.executable
        let executable: String
        if let resolved = TendExecutableResolver.executablePath(name) {
            executable = resolved
        } else if let resolved = InstalledTools.resolve(name, in: await InstalledTools.searchDirectories()) {
            executable = resolved
        } else {
            askSettingsError = String(localized: "\(provider.title) CLI was not found on your PATH or in the usual install folders.")
            return
        }
        do {
            let arguments = provider == .codex ? ["login"] : []
            let session = try await client.spawnShell(
                command: executable,
                arguments: arguments,
                cwd: FileManager.default.homeDirectoryForCurrentUser.path,
                name: String(localized: "\(provider.title) Login"),
                environment: TendProviderCredentialStore.environment(
                    ProcessInfo.processInfo.environment,
                    for: provider
                )
            )
            await refresh()
            select(.shell(session.id))
        } catch {
            askSettingsError = error.localizedDescription
        }
    }

    func refreshOperatorInbox(force: Bool = false) async {
        await refreshOperatorInbox(force: force, hostAliases: nil)
    }

    /// Reads the console mailbox of every reachable host, or only of
    /// `hostAliases` when given. Hosts are independent: a host whose read
    /// fails keeps the messages it delivered earlier and is recorded in
    /// `inboxHostFailures` until a later read of that same host succeeds.
    /// Only a full refresh prunes hosts, and only hosts that are no longer
    /// registered at all; a registered host that is merely offline or timing
    /// out keeps its history so a transient failure never empties its part of
    /// the Inbox. Internal (not private) so the contract can be unit-tested.
    func refreshOperatorInbox(
        force: Bool,
        hostAliases: Set<String>?
    ) async {
        guard !isRefreshingInbox else {
            // A read of these hosts is asked for during one that may have
            // started before (an answer sent from Home): one more follows.
            if let hostAliases { trailingInboxHosts.formUnion(hostAliases) }
            return
        }
        await performInboxRefresh(force: force, hostAliases: hostAliases)
        while !trailingInboxHosts.isEmpty {
            let hosts = trailingInboxHosts
            trailingInboxHosts.removeAll()
            await performInboxRefresh(force: false, hostAliases: hosts)
        }
    }

    private func performInboxRefresh(
        force: Bool,
        hostAliases: Set<String>?
    ) async {
        guard !isRefreshingInbox else { return }
        if !force, hostAliases == nil, Date().timeIntervalSince(lastInboxRefresh) < 4 { return }
        let generation = connectionGeneration
        inboxReadsStarted &+= 1
        let readGeneration = inboxReadsStarted
        isRefreshingInbox = true
        if hostAliases == nil { lastInboxRefresh = Date() }
        if inboxError != nil { inboxError = nil }
        defer { isRefreshingInbox = false }

        let allTargets = executionSnapshot.watchHosts.map { host -> TendWatchPane in
            host.sessions.flatMap(\.windows).flatMap(\.panes).first
                ?? TendWatchPane(host: host.host.identity, pane: .operatorRoute, agent: nil)
        }
        let targets = hostAliases.map { aliases in
            allTargets.filter { aliases.contains($0.host.alias) }
        } ?? allTargets
        var messagesByHost = Dictionary(grouping: operatorMessages) { $0.host.alias }
        var failures = inboxHostFailures
        if hostAliases == nil {
            // An empty host list means the fleet snapshot itself is missing
            // (the local host is always registered), so keep everything
            // rather than treating that as "every host was unregistered".
            let registered = Set(executionSnapshot.hosts.map(\.alias))
            if !registered.isEmpty {
                messagesByHost = messagesByHost.filter { registered.contains($0.key) }
                failures = failures.filter { registered.contains($0.key) }
                inboxReadTokens = inboxReadTokens.filter { registered.contains($0.key) }
            }
        }

        let results = await withTaskGroup(of: TendInboxFetch.self) { group in
            for target in targets {
                let token = force ? nil : inboxReadTokens[target.host.alias]
                group.addTask { [client] in
                    do {
                        let mailbox = try await client.collaborationMailbox(
                            host: target.host,
                            pane: target.pane,
                            operatorOnly: true,
                            ifUnchanged: token
                        )
                        return TendInboxFetch(target: target, mailbox: mailbox, error: nil)
                    } catch {
                        return TendInboxFetch(
                            target: target,
                            mailbox: nil,
                            error: error.localizedDescription
                        )
                    }
                }
            }
            var fetched: [TendInboxFetch] = []
            for await result in group { fetched.append(result) }
            return fetched
        }

        guard connectionGeneration == generation else { return }
        var readHosts = Set<String>()
        for result in results {
            let target = result.target
            if let mailbox = result.mailbox {
                readHosts.insert(target.host.alias)
                inboxReadTokens[target.host.alias] = mailbox.readToken
                if mailbox.unchanged {
                    failures[target.host.alias] = nil
                    continue
                }
                var seen = Set<String>()
                let humanRequests = mailbox.incoming.filter { $0.to.console == true && $0.from.console != true }
                messagesByHost[target.host.alias] = (humanRequests + mailbox.sent).compactMap { request in
                    guard seen.insert(request.id).inserted else { return nil }
                    return TendOperatorMessage(
                        host: target.host,
                        routePane: target.pane,
                        request: request
                    )
                }
                failures[target.host.alias] = nil
            } else if let error = result.error {
                inboxReadTokens[target.host.alias] = nil
                // Leave messagesByHost[alias] untouched: the last successful
                // read stays visible while the host is unreachable.
                failures[target.host.alias] = error
            }
        }

        let updatedMessages = messagesByHost.values
            .flatMap { $0 }
            .sorted { lhs, rhs in
                if lhs.request.createdAt != rhs.request.createdAt {
                    return lhs.request.createdAt > rhs.request.createdAt
                }
                return lhs.id < rhs.id
            }
        if operatorMessages != updatedMessages {
            // A question came or went: the queue of each host it changed
            // on, which lists that host's questions in Your turn and the
            // badge, is read again soon.
            let changed = Self.changedHosts(operatorMessages, updatedMessages)
            operatorMessagesRevision &+= 1
            operatorMessages = updatedMessages
            var reads: [FleetDecisionSchedule.Read] = []
            if changed.contains(where: \.local) { reads.append(.local) }
            if changed.contains(where: { !$0.local }) { reads.append(.remote) }
            homeBoard.requestDecisions(reads)
        }
        homeBoard.decisionFeed.noteMailboxRead(hosts: readHosts, generation: readGeneration, messages: updatedMessages)
        attention.ingestHumanRequests(updatedMessages)
        if inboxHostFailures != failures { inboxHostFailures = failures }
        await refreshFoldedQuestions(force: false)
    }

    /// The hosts whose messages differ between two mailbox reads. Only the
    /// requests count: `routePane` is whichever pane the read went through,
    /// and its title and command change with the agent working there, which
    /// says nothing about the host's queue (and asked for a re-read of it).
    static func changedHosts(_ old: [TendOperatorMessage], _ new: [TendOperatorMessage]) -> Set<TendFleetHostIdentity> {
        let before = Dictionary(grouping: old, by: \.host).mapValues { $0.map(\.request) }
        let after = Dictionary(grouping: new, by: \.host).mapValues { $0.map(\.request) }
        return Set(before.keys).union(after.keys).filter { before[$0] != after[$0] }
    }

    /// Which questions nobody can answer, so no badge counts them
    /// (`subject_check_v1`): this Mac's, from its queue, and other Fleet
    /// hosts', from theirs (`FleetDecisions.readsQueue`). Folding takes a
    /// day, so a read a minute old is fresh enough; Keep and Close all read
    /// at once.
    func refreshFoldedQuestions(force: Bool) async {
        guard force || Date().timeIntervalSince(lastFoldedRead) >= 60 else { return }
        lastFoldedRead = Date()
        let feed = homeBoard.decisionFeed
        let client = client
        var folded = FleetFoldedQuestions()
        if await client.supports(tendSubjectCheckCapability) {
            let generation = feed.beginLocal()
            // An unreadable local queue keeps what the badges knew.
            guard let queue = try? await client.decisionQueue(limit: 500) else { return }
            folded = FleetDecisions.foldedQuestions(queue, localHost: localHostAlias)
            // The same queue serves the rail's badge, unless a Home on
            // screen reads its own page every few seconds.
            if homeBoard.decisionPace != .home {
                // Cut to the page Home reads (`displayQueueLimit`), so the
                // badge never moves with which read came last.
                await feed.ingestLocal(queue, client: client, generation: generation)
                homeBoard.decisionPoller?.noteRead(.local)
            }
        }
        // The other hosts' queues: the feed's when it read them within the
        // minute, else read here and handed to it, never read twice.
        let hosts = fleetHosts
        let remote = hosts.filter(FleetDecisions.readsQueue).map(\.identity)
        let queues: [(host: TendFleetHostIdentity, queue: TendPendingQueue?)]
        if !force, let last = feed.lastRemoteRead, Date().timeIntervalSince(last) < 60 {
            let known = Dictionary(feed.remoteQueues.map { ($0.host.alias, $0.queue) }, uniquingKeysWith: { first, _ in first })
            queues = remote.map { ($0, known[$0.alias]) }
        } else {
            let generation = feed.beginRemote()
            let found = await FleetDecisionFeed.readRemote(client, hosts: remote)
            if feed.apply(hosts: hosts, read: remote, found: found, generation: generation) {
                homeBoard.decisionPoller?.noteRead(.remote)
            }
            queues = remote.enumerated().map { ($1, found[$0]) }
        }
        for entry in queues {
            // A host that cannot be read now folds nothing.
            folded.merge(FleetDecisions.foldedQuestions(entry.queue, localHost: entry.host.alias))
        }
        attention.ingestFoldedQuestions(folded)
    }

    func openOperatorMessage(_ message: TendOperatorMessage) {
        guard let selection = Self.operatorSelection(
            for: message,
            in: executionSnapshot
        ) else {
            inboxError = String(localized: "\(message.counterpart.label) is no longer present on \(message.host.alias). The conversation is still available, but its live agent cannot be opened.")
            return
        }
        inboxError = nil
        if case .pane(let pane) = selection {
            selectWatchPane(pane)
        } else {
            select(selection)
        }
    }

    /// Collaboration requests retain the agent's stable session identity even
    /// when tmux reuses or moves its pane. Prefer that identity, then use the
    /// room alias and pane address only as progressively weaker live fallbacks.
    /// If the agent really ended, keep the historical conversation actionable
    /// by opening its surviving window, session, or host instead of failing.
    static func operatorSelection(
        for message: TendOperatorMessage,
        in snapshot: TendExecutionSnapshot
    ) -> TendSidebarSelection? {
        let participant = message.counterpart
        let agents = snapshot.hostedAgents.filter {
            $0.host.alias == message.host.alias && $0.agent.state != "stopped"
        }

        if let exactAgent = agents.first(where: {
            $0.agent.agentSessionID == participant.agentSessionID
        }) {
            return .agent(exactAgent.id)
        }

        let participantSocket = participant.socket ?? participant.room.socket
        func matchesRoom(_ pane: TendPaneInfo) -> Bool {
            pane.stableWindowID == participant.room.windowID
                && (participantSocket == nil || pane.endpointSocket == participantSocket)
        }

        if let alias = participant.alias, !alias.isEmpty {
            let aliasMatches = agents.filter { agent in
                guard let pane = agent.pane else { return false }
                return pane.agentAlias == alias && matchesRoom(pane)
            }
            if aliasMatches.count == 1, let aliasAgent = aliasMatches.first {
                return .agent(aliasAgent.id)
            }
        }

        let panes = snapshot.watchHosts
            .first { $0.host.alias == message.host.alias }?
            .sessions.flatMap(\.windows).flatMap(\.panes) ?? []
        if let exactPane = panes.first(where: { pane in
            pane.pane.paneID == participant.pane
                && (participantSocket == nil || pane.pane.endpointSocket == participantSocket)
        }) {
            return .pane(exactPane.id)
        }

        let roomPanes = panes.filter { matchesRoom($0.pane) }
        if roomPanes.count == 1, let roomPane = roomPanes.first {
            return .pane(roomPane.id)
        }

        let host = snapshot.watchHosts.first { $0.host.alias == message.host.alias }
        let windows = host?.sessions.flatMap(\.windows) ?? []
        let roomWindows = windows.filter { window in
            window.windowID == participant.room.windowID
                && (participantSocket == nil || window.socket == participantSocket)
        }
        if roomWindows.count == 1, let roomWindow = roomWindows.first {
            return .fleetWindow(roomWindow.identity)
        }

        if let sessionID = participant.sessionID, !sessionID.isEmpty {
            let sessions = host?.sessions.filter { session in
                session.sessionID == sessionID
                    && (participantSocket == nil || session.socket == participantSocket)
            } ?? []
            if sessions.count == 1, let session = sessions.first {
                return .fleetSession(session.identity)
            }
        }

        if host != nil {
            return .host(message.host.alias)
        }
        return nil
    }

    /// Marks a reply read through the durable collaboration get operation.
    /// tendd stamps `reply_read_at` on the returned request, so it replaces
    /// the message in place immediately (a refresh that is already in flight
    /// would otherwise make the "New Reply" badge linger). The follow-up
    /// refresh is limited to the message's own host instead of re-reading
    /// every mailbox in the fleet.
    func markOperatorMessageRead(_ message: TendOperatorMessage) async {
        do {
            let updated = try await client.collaborationRequest(
                host: message.host,
                pane: message.routePane,
                requestID: message.request.id
            )
            if let index = operatorMessages.firstIndex(where: { $0.id == message.id }) {
                operatorMessages[index] = TendOperatorMessage(
                    host: message.host,
                    routePane: message.routePane,
                    request: updated
                )
            }
            await refreshOperatorInbox(force: false, hostAliases: [message.host.alias])
        } catch {
            inboxError = error.localizedDescription
        }
    }

    func presentHostRegistration() {
        prepareHostRegistration()
        isPresentingHostRegistration = true
    }

    func prepareHostRegistration() {
        hostRegistrationError = nil
    }

    func setHostLabel(host: String, key: String, value: String?) async throws {
        let document = try await client.readDaemonConfig()
        let change = value.map { "\(key)=\($0)" } ?? "\(key)-"
        _ = try await Self.runBundledTend(
            arguments: ["--config", document.path, "host", "label", host, change, "--overwrite"],
            socketPath: client.socketPath
        )
        beginConnection(replacingExistingDaemon: false)
    }

    func registerHost(_ request: TendHostRegistrationRequest) async -> Bool {
        guard !isRegisteringHost else { return false }
        let alias = request.alias.trimmingCharacters(in: .whitespacesAndNewlines)
        let ssh = request.ssh.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !alias.isEmpty, !ssh.isEmpty else {
            hostRegistrationError = String(localized: "Host alias and SSH target are required.")
            return false
        }
        isRegisteringHost = true
        hostRegistrationError = nil
        defer { isRegisteringHost = false }
        do {
            let config = try await client.readDaemonConfig()
            var arguments = [
                "--config", config.path, "host", "add", alias, ssh,
                "--mode", request.mode, "--connect", request.connect,
            ]
            let tendPath = request.tendPath.trimmingCharacters(in: .whitespacesAndNewlines)
            arguments += ["--tend-path", tendPath.isEmpty ? "tend" : tendPath]
            if let socket = request.remoteSocket?.trimmingCharacters(in: .whitespacesAndNewlines),
               !socket.isEmpty {
                arguments += ["--remote-socket", socket]
            }
            if request.overwrite { arguments.append("--overwrite") }
            _ = try await Self.runBundledTend(arguments: arguments, socketPath: client.socketPath)
            isPresentingHostRegistration = false
            try? await Task.sleep(for: .milliseconds(500))
            beginConnection(replacingExistingDaemon: false)
            return true
        } catch {
            hostRegistrationError = error.localizedDescription
            return false
        }
    }

    nonisolated private static func runBundledTend(
        arguments: [String],
        socketPath: String,
        input: String? = nil
    ) async throws -> String {
        let bundled = Bundle.main.bundleURL
            .appendingPathComponent("Contents", isDirectory: true)
            .appendingPathComponent("Helpers", isDirectory: true)
            .appendingPathComponent("tend")
        let hasBundledCLI = FileManager.default.isExecutableFile(atPath: bundled.path)
        return try await Task.detached {
            var environment = ProcessInfo.processInfo.environment
            environment["TEND_SOCKET"] = socketPath
            let result = try TendCLIProcess.run(
                executable: hasBundledCLI ? bundled : URL(fileURLWithPath: "/usr/bin/env"),
                arguments: hasBundledCLI ? arguments : ["tend"] + arguments,
                environment: environment,
                input: input.map { Data($0.utf8) }
            )
            let standardOutput = result.standardOutput
            let standardError = result.standardError
            let message = String(data: standardOutput, encoding: .utf8) ?? ""
            let errorMessage = String(data: standardError, encoding: .utf8) ?? ""
            guard result.terminationStatus == 0 else {
                let reason = errorMessage.isEmpty ? message : errorMessage
                let command = arguments.prefix(2).joined(separator: " ")
                throw TendIPCError.server(
                    reason.isEmpty ? String(localized: "tend \(command) failed") : reason
                )
            }
            return message
        }.value
    }

    @discardableResult
    func attach(pane: TendWatchPane, selectShell: Bool = true) async -> TendSession? {
        guard isConnected, !isAttachingPane else { return nil }
        isAttachingPane = true
        attachError = nil
        defer { isAttachingPane = false }
        do {
            let bundled = Bundle.main.bundleURL
                .appendingPathComponent("Contents", isDirectory: true)
                .appendingPathComponent("Helpers", isDirectory: true)
                .appendingPathComponent("tend")
            let hasBundledCLI = FileManager.default.isExecutableFile(atPath: bundled.path)
            let command = hasBundledCLI ? bundled.path : "/usr/bin/env"
            var arguments = [
                "fleet",
                "attach",
                "--fit",
                pane.host.alias,
                try Self.exactPaneAddressJSON(pane.pane),
            ]
            if !hasBundledCLI { arguments.insert("tend", at: 0) }

            var environment = ProcessInfo.processInfo.environment
            environment["TEND_SOCKET"] = client.socketPath
            environment["TERM"] = "xterm-256color"
            environment["COLORTERM"] = "truecolor"
            environment["TERM_PROGRAM"] = "Tend"
            // The app owns a fresh PTY. Inheriting a development terminal's
            // tmux markers would make `tend fleet attach` switch that other
            // client instead of attaching inside this Live Pane.
            environment.removeValue(forKey: "TMUX")
            environment.removeValue(forKey: "TMUX_PANE")
            let localDirectory = pane.host.local
                && FileManager.default.fileExists(atPath: pane.pane.currentPath)
                ? pane.pane.currentPath
                : FileManager.default.homeDirectoryForCurrentUser.path
            let session = try await client.spawnShell(
                command: command,
                arguments: arguments,
                cwd: localDirectory,
                name: "\(pane.host.alias) · \(pane.pane.windowName.isEmpty ? pane.pane.paneID : pane.pane.windowName)",
                environment: environment,
                columns: 160,
                rows: 48
            )
            await refresh()
            if selectShell {
                select(.shell(session.id))
            }
            return session
        } catch is CancellationError {
            // The caller gave up (a Live Pane closed mid-attach); nothing to report.
            return nil
        } catch {
            TendLog.app.error("pane attach failed: \(error.localizedDescription, privacy: .public)")
            attachError = error.localizedDescription
            return nil
        }
    }

    nonisolated static func exactPaneAddressJSON(_ pane: TendPaneInfo) throws -> String {
        let object: [String: Any] = [
            "window": [
                "session": [
                    "host": pane.hostKind,
                    "socket": pane.endpointSocket,
                    "session_id": pane.stableSessionID,
                ],
                "window_id": pane.stableWindowID,
            ],
            "pane_id": pane.paneID,
        ]
        let data = try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
        guard let value = String(data: data, encoding: .utf8) else {
            throw TendIPCError.server("Could not encode the exact pane address")
        }
        return value
    }

    func show(_ mode: TendSidebarMode) {
        // Like VS Code's Activity Bar, this changes the visible view
        // container without replacing whichever editor tab is active.
        if mode == .files, sidebarMode != .files, let directory = activeFileDirectory { fileRoot = directory }
        showsListOverHome = true
        sidebarMode = mode
        if mode == .inbox, isConnected {
            Task { [weak self] in await self?.refreshOperatorInbox() }
        }
    }

    func selectWatchPane(_ id: TendWatchPaneIdentity) {
        watchSelection = id
        select(.pane(id))
    }

    func selectWatchSession(_ id: TendWatchSessionIdentity) {
        select(.fleetSession(id))
    }

    func selectWatchWindow(_ id: TendWatchWindowIdentity) {
        select(.fleetWindow(id))
    }

    func select(_ selection: TendSidebarSelection) {
        switch selection {
        // Home and its Work pages fold the lists away (see
        // `isSidebarListCollapsed`); the list underneath stays as it was.
        case .workBoard, .work: break
        case .watch: sidebarMode = .watch
        case .inbox: sidebarMode = .inbox
        case .ask: sidebarMode = .ask
        case .agent(let id):
            // The side bar stays where the agent is listed — Explore when
            // its pane is in the tree, Work when it takes part in a Work —
            // and otherwise the Inbox lists it.
            let listed: Bool
            switch sidebarMode {
            case .watch: listed = hostedAgents.contains { $0.id == id && $0.pane != nil }
            case .work: listed = workGroups.contains { $0.participants.contains { $0.id == id } }
            case .inbox: listed = true
            case .ask, .shells, .files: listed = false
            }
            if !listed { sidebarMode = .inbox }
        case .host: sidebarMode = .watch
        case .fleetSession: sidebarMode = .watch
        case .fleetWindow: sidebarMode = .watch
        case .shell: sidebarMode = .shells
        case .pane: sidebarMode = .watch
        case .file(let location):
            if fileRoot?.contains(location) != true { fileRoot = location.parent }
            sidebarMode = .files
        }
        sidebarSelection = selection
    }

    /// Focus an already-open editor without coupling it to an Activity Bar
    /// container change.
    func activateEditor(_ selection: TendSidebarSelection?) {
        sidebarSelection = selection
        // Fleet pane editors and the global Watch/Ask tools share the
        // execution navigator. Returning to an already-open pane tab must
        // restore its Explorer highlight as well as the editor content.
        switch selection {
        case .file(let location):
            if fileRoot?.contains(location) != true { fileRoot = location.parent }
            sidebarMode = .files
        case .pane(let id):
            watchSelection = id
            sidebarMode = .watch
        case .watch, .fleetSession, .fleetWindow:
            sidebarMode = .watch
        case .inbox, .agent:
            sidebarMode = .inbox
        case .ask:
            sidebarMode = .ask
        default:
            break
        }
    }

    func terminateSelectedSession() {
        guard let selectedSessionID else { return }
        terminateSession(id: selectedSessionID)
    }

    func terminateSession(id: String) {
        guard isConnected, !isTerminatingSession,
              sessions.contains(where: { $0.id == id && !$0.exited }) else { return }
        isTerminatingSession = true
        Task {
            defer { isTerminatingSession = false }
            do {
                try await client.terminateSession(id: id)
                await refresh()
            } catch {
                TendLog.app.error(
                    "session termination failed: \(error.localizedDescription, privacy: .public)"
                )
                connectionState = .failed(error.localizedDescription)
            }
        }
    }

    private func reconcileSelection() {
        guard let sidebarSelection else {
            // Nothing selected: the Shells tab may legitimately be empty (or
            // show only exited shells); every other mode falls back to the
            // Work board.
            if sidebarMode != .shells && sidebarMode != .files {
                self.sidebarSelection = .workBoard
            }
            return
        }
        if isSelectionAvailable(sidebarSelection) { return }
        if sidebarMode == .shells {
            // A shell that exited stays listed in the tab until the user
            // removes it; losing the selection must not throw the user out
            // of the Shells tab.
            self.sidebarSelection = nil
            return
        }

        self.sidebarSelection = .workBoard
    }

    /// Lists a session tendd just spawned and selects it right away. A
    /// `refresh()` that is already in flight would otherwise return before
    /// the new session is known, and the editor showed an empty placeholder
    /// until the next 15 s refresh.
    func registerSpawnedSession(_ session: TendSession) {
        if !sessions.contains(where: { $0.id == session.id }) {
            sessions.append(session)
        }
        select(.shell(session.id))
    }

    private func reconcileWatchSelection() {
        let panes = executionSnapshot.watchHosts
            .flatMap(\.sessions)
            .flatMap(\.windows)
            .flatMap(\.panes)
        if let watchSelection, panes.contains(where: { $0.id == watchSelection }) {
            return
        }
        watchSelection = panes.first(where: { pane in
            pane.needsAttention
        })?.id ?? panes.first?.id
    }

    func isSelectionAvailable(_ selection: TendSidebarSelection) -> Bool {
        switch selection {
        case .workBoard, .watch, .inbox, .ask, .file:
            true
        case .work(let key):
            workGroups.contains { $0.identity == key }
        case .agent(let id):
            hostedAgentIndex.byID[id] != nil
        case .host(let id):
            fleetHosts.contains { $0.id == id }
        case .fleetSession(let id):
            executionSnapshot.watchSession(id: id) != nil
        case .fleetWindow(let id):
            executionSnapshot.watchWindow(id: id) != nil
        case .shell(let id):
            sessions.contains { $0.id == id && !$0.exited }
        case .pane(let id):
            executionSnapshot.watchPane(id: id) != nil
        }
    }

}

/// One choice of a template; a fresh id makes choosing the same template
/// twice two distinct events.
struct TendTemplateChoice: Equatable {
    let id = UUID()
    let pipeline: String?
}

/// Full refresh requests that arrived while another refresh held the slot.
/// Orders reads of one source that race: each takes a token when it starts,
/// and a result applies only if no read that started later has applied.
struct TendReadFence {
    private var started: UInt64 = 0
    private var applied: UInt64 = 0

    mutating func begin() -> UInt64 {
        started &+= 1
        return started
    }

    /// Whether the read that took `token` may apply; records it if so.
    mutating func adopt(_ token: UInt64) -> Bool {
        guard token > applied else { return false }
        applied = token
        return true
    }
}

/// Which reads a reconciliation turn leaves to a live push stream.
struct TendStreamedReads: Equatable {
    let fleet: Bool
    let ask: Bool
    let pipeline: Bool

    /// `fleet`: the Fleet stream is live with per-host stamps and the last
    /// whole read is recent and succeeded. Only a `light` (reconciliation)
    /// refresh skips anything.
    init(light: Bool, fleet: Bool, ask: Bool, pipeline: Bool) {
        self.fleet = light && fleet
        self.ask = light && ask
        self.pipeline = light && pipeline
    }
}

/// Whether a push stream is acknowledged and still open. A late ack of an
/// attempt that already ended cannot mark a newer one live.
struct TendStreamLiveness {
    private var attempt: UInt64 = 0
    private var liveAttempt: UInt64?

    var live: Bool { liveAttempt != nil }

    mutating func opened() -> UInt64 {
        attempt &+= 1
        liveAttempt = nil
        return attempt
    }

    /// The attempt's ack arrived; false when it is no longer the current one.
    mutating func ready(_ ready: UInt64) -> Bool {
        guard ready == attempt else { return false }
        liveAttempt = ready
        return true
    }

    mutating func ended(_ ended: UInt64) {
        guard ended == attempt else { return }
        attempt &+= 1
        liveAttempt = nil
    }

    mutating func reset() {
        attempt &+= 1
        liveAttempt = nil
    }
}

private struct PendingFullRefresh {
    /// `nil` applies the result whatever the connection generation; a
    /// generation-scoped request is dropped if the connection moved on.
    var generation: UInt64?
    /// Only a reconciliation turn asked: reads a live stream already
    /// carries may be skipped. Any other request makes it a full read.
    var light = false
    var waiters: [CheckedContinuation<Void, Never>] = []

    mutating func merge(generation other: UInt64?, light otherLight: Bool = false) {
        light = light && otherLight
        guard let current = generation, let other else {
            generation = nil
            return
        }
        generation = max(current, other)
    }
}
