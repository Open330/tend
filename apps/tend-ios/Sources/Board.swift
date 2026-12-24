// Home's board as tendd computes it (`GET /api/device/home`): the Mac's
// lanes of Work units and decisions, grouped by project, with each unit's
// fold flags, plus the backlog. The daemon decides what is in which lane
// (home_board.rs, FleetBoard on the Mac); this file only reads it and
// applies the Mac's folds, as the web Home does (home-board.mjs,
// `fromServerBoard`). Decoding is lenient per item: one entry this app
// cannot read is counted, never fatal.
import Foundation

/// A text from the board: plain, or `{key, …}` for words the app owns.
indirect enum BoardText: Decodable, Hashable, Sendable {
    case plain(String)
    case keyed(String, [String: BoardText])

    private struct Key: CodingKey {
        let stringValue: String
        var intValue: Int? { nil }
        init(stringValue: String) { self.stringValue = stringValue }
        init?(intValue: Int) { nil }
    }

    init(from decoder: Decoder) throws {
        if let single = try? decoder.singleValueContainer() {
            if let text = try? single.decode(String.self) { self = .plain(text); return }
            if let number = try? single.decode(Int.self) { self = .plain(String(number)); return }
            if let flag = try? single.decode(Bool.self) { self = .plain(String(flag)); return }
        }
        let values = try decoder.container(keyedBy: Key.self)
        let key = try values.decode(String.self, forKey: Key(stringValue: "key"))
        var args: [String: BoardText] = [:]
        for name in values.allKeys where name.stringValue != "key" {
            if let arg = try? values.decode(BoardText.self, forKey: name) { args[name.stringValue] = arg }
        }
        self = .keyed(key, args)
    }

    /// The words, as the web Home and the Mac say them; "" for a key this
    /// app does not know (the caller falls back).
    var words: String {
        switch self {
        case .plain(let text): return text
        case .keyed(let key, let args):
            func arg(_ name: String) -> String { args[name]?.words ?? "" }
            switch key {
            case "status": return Self.status(arg("status"))
            case "background_task": return String(localized: "⟳ Background task")
            case "reply_ready": return String(localized: "Reply from \(arg("who")) is ready")
            case "kind_on_host": return String(localized: "\(arg("kind")) on \(arg("host"))")
            case "asks_to_choose": return String(localized: "Asks you to choose. Open to see the question.")
            case "waits_for_answer": return String(localized: "Waits for your answer. Open to see the question.")
            case "stage_is":
                return arg("status") == "failed"
                    ? String(localized: "Stage \(arg("stage")) is Error")
                    : String(localized: "Stage \(arg("stage")) is Blocked")
            case "waiting_for_agents": return String(localized: "Waiting for its agents to start")
            case "owner_says": return "\(arg("owner")): \(arg("text"))"
            case "waiting_on": return String(localized: "Waiting on \(arg("owner")): \(arg("text"))")
            default: return ""
            }
        }
    }

    private static func status(_ status: String) -> String {
        switch status {
        case "limited": String(localized: "Limited")
        case "asked": String(localized: "Asked you")
        case "background": String(localized: "In background")
        case "working": String(localized: "Working")
        case "starting": String(localized: "Starting")
        case "idle": String(localized: "Idle")
        case "error": String(localized: "Error")
        case "waiting_input": String(localized: "Waiting for input")
        case "waiting_choice": String(localized: "Waiting for choice")
        case "stopped": String(localized: "Stopped")
        case "unknown": String(localized: "Unknown — tend doctor --observe")
        default: status
        }
    }

    /// The `status` inside a `{key: "status"}` text, for its colour.
    var statusName: String? {
        if case .keyed("status", let args) = self, case .plain(let name)? = args["status"] { return name }
        return nil
    }
}

/// An agent a unit names (no pane or socket: a capture names it by host
/// and session).
struct BoardAgent: Decodable, Hashable, Sendable, Identifiable {
    let host: String
    let local: Bool
    let sessionID: String?
    let kind: String?
    let name: String?
    let owner: String?
    let state: String?
    let status: BoardText?
    let needsAttention: Bool
    let since: Date?

    var id: String { "\(host):\(sessionID ?? name ?? "")" }

    enum CodingKeys: String, CodingKey {
        case host, local, kind, name, owner, state, status
        case sessionID = "session_id"
        case needsAttention = "needs_attention"
        case since = "state_entered_at"
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        func text(_ key: CodingKeys) -> String? {
            ((try? values.decodeIfPresent(String.self, forKey: key)) ?? nil).flatMap { $0.isEmpty ? nil : $0 }
        }
        host = text(.host) ?? ""
        local = (try? values.decodeIfPresent(Bool.self, forKey: .local)) ?? false
        sessionID = text(.sessionID)
        kind = text(.kind)
        name = text(.name)
        owner = text(.owner)
        state = text(.state)
        status = (try? values.decodeIfPresent(BoardText.self, forKey: .status)) ?? nil
        needsAttention = (try? values.decodeIfPresent(Bool.self, forKey: .needsAttention)) ?? false
        since = text(.since).flatMap(Timestamp.parse)
    }

    /// The board's word wins over the raw state: "asked" is a turn that
    /// asked, "unknown" a Working tendd no longer vouches for.
    var agentStatus: AgentStatus {
        switch status?.statusName {
        case "asked": AgentStatus(state: "waiting_choice")
        case "unknown": .other
        case "background": .background
        default: AgentStatus(state: state ?? "")
        }
    }
    var label: String { owner ?? name ?? kind ?? String(localized: "Agent") }
}

/// One stage of a Work, as its stage bar draws it.
struct BoardStage: Decodable, Hashable, Sendable {
    enum State: String, Sendable { case needsYou = "needs_you", running, done, waiting }

    let name: String
    let owner: String?
    let kind: String?
    let state: State

    enum CodingKeys: String, CodingKey { case name, owner, kind, state }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        name = (try? values.decodeIfPresent(String.self, forKey: .name)) ?? ""
        owner = (try? values.decodeIfPresent(String.self, forKey: .owner)) ?? nil
        kind = (try? values.decodeIfPresent(String.self, forKey: .kind)) ?? nil
        state = ((try? values.decodeIfPresent(String.self, forKey: .state)) ?? nil).flatMap(State.init(rawValue:)) ?? .waiting
    }
}

/// What a unit is a unit of (`source`): a Work names its workspace and
/// id; anything else (one agent on its own) has a kind and nothing more.
struct BoardSource: Decodable, Hashable, Sendable {
    let kind: String
    let workspace: String?
    let work: String?

    enum CodingKeys: String, CodingKey { case kind, workspace, work }

    init(kind: String, workspace: String?, work: String?) {
        self.kind = kind
        self.workspace = workspace
        self.work = work
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        func text(_ key: CodingKeys) -> String? {
            if let text = (try? values.decodeIfPresent(String.self, forKey: key)) ?? nil { return text }
            return ((try? values.decodeIfPresent(Int.self, forKey: key)) ?? nil).map(String.init)
        }
        kind = text(.kind) ?? ""
        workspace = text(.workspace)
        work = text(.work)
    }
}

/// A unit of work: one Work with its stages, or one agent on its own.
struct LaterCard: Identifiable, Hashable, Sendable {
    let id: String
    let revision: String
    var triage: TurnTriageTarget? = nil
    var snoozeWake: TurnSnoozeWake? = nil
    var stale = false
    var staleClose = false
}

struct BoardRun: Decodable, Hashable, Sendable {
    let host: String
    let generation: UInt64?
    let checkout: String?
    let branch: String?
    let terminals: [String]
}

struct BoardUnit: Decodable, Hashable, Sendable, Identifiable {
    let id: String
    let later: LaterCard?
    let lane: Lane
    let title: BoardText
    let headline: BoardText?
    let stages: [BoardStage]
    let repo: String?
    let hostAliases: [String]
    let agentKinds: [String]
    let agents: [BoardAgent]
    let helpers: [BoardAgent]
    let providerApprovals: [TendProviderApproval]
    let hasProviderApproval: Bool
    /// Whom the person would talk to; nil when nobody is on the stage.
    let focus: BoardAgent?
    let since: Date?
    let shownTime: Date?
    let handledLimit: Bool
    let orphanHelper: Bool
    let probableHelper: Bool
    let emptySession: Bool
    let recent: Bool
    /// `recent`, `older` or `stale` by the last turn (Finished only); an
    /// older tendd sends only `recent`.
    let ageGroup: String
    /// Set aside with Looks Good; also set here for a mark this device
    /// made that the board has not confirmed yet (`DeviceHome.holding`).
    var reviewed: Bool
    let requestedByPerson: Bool
    /// The result on screen, for Looks Good (finished units only): tendd
    /// refuses a mark whose key no longer names the unit's result.
    let reviewKey: String?
    /// The Work it is (`source`); nil from an older tendd, or one this app
    /// cannot read: then only its agents' own decisions are its own.
    let source: BoardSource?
    let runs: [BoardRun]
    let mine: Bool

    enum CodingKeys: String, CodingKey {
        case id, lane, title, headline, stages, repo, agents, helpers, focus, since, recent, reviewed, source, authority, runs, mine, triage
        case stale
        case snoozeWake = "snooze_wake"
        case laterRevision = "later_revision"
        case providerApprovals = "provider_approvals"
        case hasProviderApproval = "has_provider_approval"
        case reviewKey = "review_key"
        case hostAliases = "host_aliases"
        case agentKinds = "agent_kinds"
        case shownTime = "shown_time"
        case handledLimit = "handled_limit"
        case orphanHelper = "orphan_helper"
        case probableHelper = "probable_helper"
        case emptySession = "empty_session"
        case requestedByPerson = "requested_by_person"
        case ageGroup = "age_group"
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        func flag(_ key: CodingKeys, _ otherwise: Bool = false) -> Bool {
            (try? values.decodeIfPresent(Bool.self, forKey: key)) ?? nil ?? otherwise
        }
        func time(_ key: CodingKeys) -> Date? {
            ((try? values.decodeIfPresent(String.self, forKey: key)) ?? nil).flatMap(Timestamp.parse)
        }
        func refs(_ key: CodingKeys) -> [BoardAgent] {
            ((try? values.decodeIfPresent([TendLenient<BoardAgent>].self, forKey: key)) ?? nil)?.compactMap(\.value) ?? []
        }
        let decodedID = try values.decode(String.self, forKey: .id)
        id = decodedID
        let authority = (try? values.decodeIfPresent(String.self, forKey: .authority)) ?? nil
        let laterRevision = (try? values.decodeIfPresent(String.self, forKey: .laterRevision)) ?? nil
        let wake = try? values.decode(TurnSnoozeWake.self, forKey: .snoozeWake)
        let triage = try? values.decode(TurnTriageTarget.self, forKey: .triage)
        later = laterRevision.map {
            LaterCard(id: authority ?? decodedID, revision: $0, triage: triage, snoozeWake: wake, stale: flag(.stale))
        }
        lane = switch (try? values.decodeIfPresent(String.self, forKey: .lane)) ?? nil {
        case "needs_you": .yourTurn
        case "finished": .finished
        default: .inProgress
        }
        mine = flag(.mine)
        title = (try? values.decodeIfPresent(BoardText.self, forKey: .title)) ?? nil ?? .plain("")
        headline = (try? values.decodeIfPresent(BoardText.self, forKey: .headline)) ?? nil
        stages = ((try? values.decodeIfPresent([TendLenient<BoardStage>].self, forKey: .stages)) ?? nil)?.compactMap(\.value) ?? []
        repo = ((try? values.decodeIfPresent(String.self, forKey: .repo)) ?? nil).flatMap { $0.isEmpty ? nil : $0 }
        hostAliases = (try? values.decodeIfPresent([String].self, forKey: .hostAliases)) ?? nil ?? []
        providerApprovals = (try? values.decodeIfPresent([TendProviderApproval].self, forKey: .providerApprovals)) ?? []
        hasProviderApproval = flag(.hasProviderApproval) || !providerApprovals.isEmpty
        agentKinds = (try? values.decodeIfPresent([String].self, forKey: .agentKinds)) ?? nil ?? []
        agents = refs(.agents)
        helpers = refs(.helpers)
        focus = (try? values.decodeIfPresent(BoardAgent.self, forKey: .focus)) ?? nil
        since = time(.since)
        shownTime = time(.shownTime)
        handledLimit = flag(.handledLimit)
        orphanHelper = flag(.orphanHelper)
        probableHelper = flag(.probableHelper)
        emptySession = flag(.emptySession)
        recent = flag(.recent, true)
        ageGroup = ((try? values.decodeIfPresent(String.self, forKey: .ageGroup)) ?? nil) ?? (recent ? "recent" : "older")
        reviewed = flag(.reviewed)
        requestedByPerson = flag(.requestedByPerson)
        reviewKey = ((try? values.decodeIfPresent(String.self, forKey: .reviewKey)) ?? nil).flatMap { $0.isEmpty ? nil : $0 }
        source = (try? values.decodeIfPresent(BoardSource.self, forKey: .source)) ?? nil
        runs = (try? values.decode([TendLenient<BoardRun>].self, forKey: .runs))?.compactMap(\.value) ?? []
    }

    /// The title in words; a key this app does not know falls back to the
    /// focus agent's name.
    var titleText: String {
        title.words.nonEmpty ?? focus?.label ?? String(localized: "Task")
    }

    var headlineText: String? { headline?.words.nonEmpty }

    var time: Date? { shownTime ?? since }

    /// An agent of it goes on by itself when its background work finishes;
    /// not said again under a headline that is only that status.
    var inBackground: Bool {
        lane != .yourTurn && headline?.statusName != "background" && agents.contains { $0.agentStatus == .background }
    }

    /// The hosts it runs on, first the focus agent's.
    var hosts: [String] {
        var out: [String] = []
        for alias in [focus?.host].compactMap({ $0 }) + hostAliases + agents.map(\.host) where !alias.isEmpty && !out.contains(alias) {
            out.append(alias)
        }
        return out
    }

    /// The stage on now: the first not done (the Mac's `currentStageIndex`).
    var currentStage: Int? {
        stages.firstIndex { $0.state != .done } ?? (stages.isEmpty ? nil : stages.count - 1)
    }

    var doneStages: Int { stages.filter { $0.state == .done }.count }

    /// The questions and results that belong to this unit, in the order
    /// given (the Mac's `TaskResult.decisions`, the web's `taskDecisions`):
    /// one naming a Work belongs to that Work only, on one of its hosts
    /// (its agents' and helpers' when the board names none; this host for
    /// a unit with none at all), in its workspace when it names
    /// one and otherwise only when one of its agents asked; one naming no
    /// Work belongs to the unit whose agent or helper asked it. Questions
    /// nobody can answer are never in it.
    func ownDecisions(_ decisions: [PendingDecision]) -> [PendingDecision] {
        let sessions = Set((agents + helpers).compactMap { ref in ref.sessionID.map { "\(ref.host)\n\($0)" } })
        // Its hosts as the board names them; without them, where its
        // agents and helpers are (the web's `taskDecisions`).
        let onHosts = Set((hostAliases.isEmpty ? (agents + helpers).map(\.host) : hostAliases).filter { !$0.isEmpty })
        let work = source?.kind == "work" ? source : nil
        return decisions.filter { decision in
            guard decision.unanswerable == nil else { return false }
            switch decision.kind {
            case .question, .result: break
            case .waiting: return false
            }
            let mine = decision.askerSession.map { sessions.contains("\(decision.host)\n\($0)") } ?? false
            guard let named = decision.workRef else { return mine }
            guard let work, work.work == named.work else { return false }
            guard onHosts.isEmpty ? decision.hostIsLocal : onHosts.contains(decision.host) else { return false }
            if let workspace = named.workspace { return workspace == (work.workspace ?? "") }
            return mine
        }
    }
}

extension PendingDecision {
    /// The session that asked: a question's sender, a result's target.
    var askerSession: String? {
        switch kind {
        case .question(let entry): entry.fromSessionID.nonEmpty
        case .result(let item): item.target.sessionID?.nonEmpty
        case .waiting: nil
        }
    }

    /// The Work it names, with its workspace when it names one.
    var workRef: (workspace: String?, work: String)? {
        switch kind {
        case .question(let entry):
            guard let work = entry.workID?.nonEmpty else { return nil }
            return (entry.workspaceID?.nonEmpty, work)
        case .result(let item):
            guard let work = item.target.work?.nonEmpty else { return nil }
            return (item.target.workspace?.nonEmpty, work)
        case .waiting: return nil
        }
    }
}

/// A host the board covers.
struct BoardHost: Decodable, Hashable, Sendable {
    let alias: String
    let local: Bool
    let state: String

    enum CodingKeys: String, CodingKey { case alias, local, state }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        alias = try values.decode(String.self, forKey: .alias)
        local = (try? values.decodeIfPresent(Bool.self, forKey: .local)) ?? nil ?? false
        state = (try? values.decodeIfPresent(String.self, forKey: .state)) ?? nil ?? "unknown"
    }
}

/// What one host's decision queue covers and could not read: an empty
/// Your turn is all clear only when every host's queue was read in full.
struct BoardDecisionHost: Decodable, Hashable, Sendable {
    let alias: String
    let nodeID: String?
    let local: Bool
    let control: Bool
    let truncated: Bool
    let unavailable: [String]
    /// `subject_check_v1`: questions nobody can answer can be kept here,
    /// closed while `close_unanswerable` is on, and how many there are,
    /// exact even when the list was cut.
    var subjectCheck = false
    var closeUnanswerable = false
    var unanswerableCount = 0
    /// How many external participants' items wait on this host: a count
    /// only (tendd never sends a device those cards). 0 from an older tendd.
    var externalWaiting = 0
    /// Takes an explicit approval from a paired device with operate access
    /// as the owner's verified decision (`owner_approvals`).
    var ownerApprovals = false

    enum CodingKeys: String, CodingKey {
        case alias, local, control, truncated, unavailable
        case nodeID = "node_id"
        case ownerApprovals = "owner_approvals"
        case subjectCheck = "subject_check"
        case closeUnanswerable = "close_unanswerable"
        case unanswerableCount = "unanswerable_count"
        case externalWaiting = "external_waiting"
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        alias = try values.decode(String.self, forKey: .alias)
        nodeID = try? values.decodeIfPresent(String.self, forKey: .nodeID)
        local = (try? values.decodeIfPresent(Bool.self, forKey: .local)) ?? nil ?? false
        control = (try? values.decodeIfPresent(Bool.self, forKey: .control)) ?? nil ?? local
        truncated = (try? values.decodeIfPresent(Bool.self, forKey: .truncated)) ?? nil ?? false
        unavailable = (try? values.decodeIfPresent([String].self, forKey: .unavailable)) ?? nil ?? []
        subjectCheck = (try? values.decodeIfPresent(Bool.self, forKey: .subjectCheck)) ?? nil ?? false
        closeUnanswerable = (try? values.decodeIfPresent(Bool.self, forKey: .closeUnanswerable)) ?? nil ?? false
        unanswerableCount = (try? values.decodeIfPresent(Int.self, forKey: .unanswerableCount)) ?? nil ?? 0
        externalWaiting = max(0, (try? values.decodeIfPresent(Int.self, forKey: .externalWaiting)) ?? nil ?? 0)
        ownerApprovals = (try? values.decodeIfPresent(Bool.self, forKey: .ownerApprovals)) ?? nil ?? false
    }
}

/// Planned Work, not started (`work_backlog`): shown, not started from
/// here (a device starts new work only).
struct BacklogRecord: Decodable, Hashable, Sendable, Identifiable {
    let workspace: String?
    let work: String
    let title: String?
    let line: String?
    let priority: Int?
    let pipeline: String?
    let project: String?

    var id: String { "\(workspace ?? "")/\(work)" }
    var titleText: String { title?.nonEmpty ?? work }

    func operatorURL(at origin: ServerOrigin) -> URL? {
        var url = URLComponents(url: origin.endpoint("/home"), resolvingAgainstBaseURL: false)
        var link = URLComponents()
        link.queryItems = [URLQueryItem(name: "item", value: "backlog:" + id)]
        // Web uses URLSearchParams, which decodes a bare plus as a space.
        url?.percentEncodedFragment = link.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
        return url?.url
    }
}

/// One item in a lane.
enum BoardItem: Hashable, Sendable, Identifiable {
    case unit(BoardUnit)
    case decision(PendingDecision)

    var mine: Bool {
        switch self {
        case .unit(let unit): unit.mine
        case .decision(let decision): decision.mine
        }
    }

    var turnCategory: TurnFilter {
        switch self {
        case .unit(let unit): .waiting(hasApproval: unit.hasProviderApproval)
        case .decision(let decision): decision.turnCategory
        }
    }

    var triageHost: String {
        switch self {
        case .unit(let unit): unit.hosts.first ?? "local"
        case .decision(let decision): decision.host
        }
    }

    var triageRow: TurnTriageRow? {
        guard let target = later?.triage else { return nil }
        switch self {
        case .unit(let unit): return TurnTriageRow(target: target, title: unit.titleText, canWait: false, stale: later?.stale == true)
        case .decision(let decision):
            let canWait = if case .question(let q) = decision.kind { q.canWaitOutside == true } else { false }
            return TurnTriageRow(target: target, title: decision.title, canWait: canWait, canClose: later?.staleClose == true, stale: later?.stale == true)
        }
    }

    var later: LaterCard? {
        switch self {
        case .unit(let unit): unit.later
        case .decision(let decision): decision.later
        }
    }

    var id: String {
        switch self {
        case .unit(let unit): "u:" + unit.id
        case .decision(let decision): "d:" + decision.id
        }
    }
}

struct BoardGroup: Hashable, Sendable, Identifiable {
    let project: String?
    let system: Bool
    let items: [BoardItem]

    var host: String? = nil
    var projectID: String? = nil
    var id: String { (system ? "\u{0}system" : projectID ?? project ?? "") + (host.map { "\u{0}" + $0 } ?? "") }
}

/// Home's numbers as tendd counts them (`counts`, apps/shared/Design/
/// COUNTS.md): shown as given. Read field by field, so a field this app
/// cannot read falls back to its own count of what is listed.
struct BoardCounts: Decodable, Hashable, Sendable {
    let yourTurn: Int?
    let actionable: Int?
    let cantAnswer: Int?
    let inProgress: Int?
    var finished: Int?
    /// Of `finished`, the main list: Finished's header. Its "Earlier" row
    /// counts its own.
    var finishedShown: Int?
    var finishedOlder: Int?
    var finishedStale: Int?
    /// Older and stale together: Finished's one "Earlier" row (idle over
    /// a day). Absent from an older tendd: counted here.
    var finishedEarlier: Int?
    /// What only tells (`lanes.fyi`): never in Your turn's number.
    var fyi: Int?
    var reviewed: Int?
    /// `complete` or `partial`, about the decision queues only.
    let coverage: String?

    enum CodingKeys: String, CodingKey {
        case actionable, finished, reviewed, coverage, fyi
        case finishedEarlier = "finished_earlier"
        case yourTurn = "your_turn"
        case cantAnswer = "cant_answer"
        case inProgress = "in_progress"
        case finishedShown = "finished_shown"
        case finishedOlder = "finished_older"
        case finishedStale = "finished_stale"
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        func number(_ key: CodingKeys) -> Int? {
            ((try? values.decodeIfPresent(Int.self, forKey: key)) ?? nil).flatMap { $0 >= 0 ? $0 : nil }
        }
        yourTurn = number(.yourTurn)
        actionable = number(.actionable)
        cantAnswer = number(.cantAnswer)
        inProgress = number(.inProgress)
        finished = number(.finished)
        finishedShown = number(.finishedShown)
        finishedOlder = number(.finishedOlder)
        finishedStale = number(.finishedStale)
        finishedEarlier = number(.finishedEarlier)
        fyi = number(.fyi)
        reviewed = number(.reviewed)
        coverage = (try? values.decodeIfPresent(String.self, forKey: .coverage)) ?? nil
    }
}

struct ScheduledStart: Decodable, Hashable, Identifiable, Sendable {
    let id: String
    let title: String
    let state: String
    let wait: String?

    var detail: String {
        switch state {
        case "starting": String(localized: "Starting")
        case "sending": String(localized: "Sending")
        case "uncertain": String(localized: "May already have been sent — check the agent")
        default: wait.map { ScheduledStartWait(rawValue: $0).text } ?? String(localized: "Waiting for the scheduler")
        }
    }
}

/// `GET /api/device/home`.
struct DeviceHome: Decodable, Hashable, Sendable {
    let hosts: [BoardHost]
    let decisionHosts: [BoardDecisionHost]
    /// Each lane's groups, in the daemon's order.
    private(set) var lanes: [Lane: [BoardGroup]]
    let backlog: [BacklogRecord]
    let scheduled: [ScheduledStart]
    /// Board entries this app could not read, per lane.
    let undecoded: [Lane: Int]
    /// Whether every host's queue coverage was read: false when the board
    /// sent none, or a record this app could not read.
    let coverageKnown: Bool
    /// tendd's own counts; nil from an older tendd, which leaves the
    /// counting to this app by the same rules.
    private(set) var counts: BoardCounts?
    /// Whether Looks Good marks were read: only then is `reviewed` told.
    let reviewedMarks: Bool
    let turnTargeting: Bool
    let bulkOlder: Bool
    let olderSuggestions: Bool
    /// The dashboard signs this device's approvals for its Fleet hosts
    /// (`remote_approvals`); absent (an older tend) is no.
    let remoteApprovals: Bool
    let waitingOnYou: [BoardItem]
    let older: [BoardItem]
    let deferred: [BoardItem]
    let needsAccount: [BoardItem]

    enum CodingKeys: String, CodingKey {
        case hosts, lanes, backlog, scheduled, counts
        case decisionHosts = "decision_hosts"
        case reviewedMarks = "reviewed_marks"
        case turnTargeting = "person_targeting"
        case bulkOlder = "bulk_older"
        case olderSuggestions = "older_suggestions"
        case remoteApprovals = "remote_approvals"
    }

    private struct RawLane: Decodable { let groups: [RawGroup]? }
    private struct RawGroup: Decodable {
        let project: String?
        let system: Bool?
        let items: [RawItem]?
        let projectID: String?

        enum CodingKeys: String, CodingKey {
            case project, system, items
            case projectID = "project_id"
        }
    }

    /// A unit, or a decision exactly as the queue lists it plus its host
    /// and whether it can be decided from here.
    private struct RawItem: Decodable {
        let item: Parsed?

        enum Parsed {
            case unit(BoardUnit)
            case decision(TendPendingItem, host: String, actionable: Bool, fyi: Bool)
        }

        let later: LaterCard?
        let older: Bool
        let overdue: Bool
        let mine: Bool

        func decision(local: [String: Bool], nodes: [String: String], approvers: Set<String>, fyi: Bool? = nil) -> PendingDecision? {
            guard case .decision(let entry, let host, let actionable, let tells) = item else { return nil }
            var decision = PendingDecision(entry, host: host, hostIsLocal: local[host] ?? false, decidable: actionable, fyi: fyi ?? tells)
            decision.hostNode = nodes[host]
            decision.approvesHere = decision.hostIsLocal || approvers.contains(host)
            decision.later = later
            decision.older = older
            decision.mine = mine
            decision.overdue = overdue
            return decision
        }

        private enum Keys: String, CodingKey {
            case kind, host, actionable, attention, authority, older, stale, overdue, mine, triage
            case staleClose = "stale_close"
            case snoozeWake = "snooze_wake"
            case laterRevision = "later_revision"
        }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: Keys.self)
            let authority = (try? values.decodeIfPresent(String.self, forKey: .authority)) ?? nil
            let revision = (try? values.decodeIfPresent(String.self, forKey: .laterRevision)) ?? nil
            let wake = try? values.decode(TurnSnoozeWake.self, forKey: .snoozeWake)
            let triage = try? values.decode(TurnTriageTarget.self, forKey: .triage)
            let stale = (try? values.decodeIfPresent(Bool.self, forKey: .stale)) ?? false
            let staleClose = (try? values.decodeIfPresent(Bool.self, forKey: .staleClose)) ?? false
            later = authority.flatMap { id in
                revision.map { LaterCard(id: id, revision: $0, triage: triage, snoozeWake: wake, stale: stale, staleClose: staleClose) }
            }
            older = (try? values.decodeIfPresent(Bool.self, forKey: .older)) ?? false
            mine = (try? values.decodeIfPresent(Bool.self, forKey: .mine)) ?? false
            overdue = (try? values.decodeIfPresent(Bool.self, forKey: .overdue)) ?? false
            let kind = (try? values.decodeIfPresent(String.self, forKey: .kind)) ?? nil
            if kind == "unit" {
                item = (try? BoardUnit(from: decoder)).map(Parsed.unit)
            } else if let entry = try? TendPendingItem(from: decoder),
                      let host = (try? values.decodeIfPresent(String.self, forKey: .host)) ?? nil {
                let actionable = (try? values.decodeIfPresent(Bool.self, forKey: .actionable)) ?? nil ?? false
                // Absent (an older tendd) or anything else: a decision.
                let fyi = ((try? values.decodeIfPresent(String.self, forKey: .attention)) ?? nil) == "fyi"
                item = .decision(entry, host: host, actionable: actionable, fyi: fyi)
            } else {
                item = nil
            }
        }
    }

    private struct RawLanes: Decodable {
        // Your turn is required: without it nothing can be said about
        // what needs the person.
        let needsYou: RawLane
        let running: RawLane?
        let finished: RawLane?
        /// What only tells; absent from an older tendd.
        let fyi: RawLane?
        let deferred: RawLane?
        let needsAccount: RawLane?
        let waitingOnYou: RawLane?
        enum CodingKeys: String, CodingKey {
            case running, finished, fyi, deferred
            case needsYou = "needs_you"
            case needsAccount = "needs_account"
            case waitingOnYou = "waiting_on_you"
        }
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        hosts = ((try? values.decodeIfPresent([TendLenient<BoardHost>].self, forKey: .hosts)) ?? nil)?.compactMap(\.value) ?? []
        let coverage = (try? values.decodeIfPresent([TendLenient<BoardDecisionHost>].self, forKey: .decisionHosts)) ?? nil
        let readHosts = coverage?.compactMap(\.value) ?? []
        decisionHosts = readHosts
        // No host's queue at all says nothing about what is waiting.
        coverageKnown = coverage.map { !$0.isEmpty && $0.count == readHosts.count } ?? false
        backlog = ((try? values.decodeIfPresent([TendLenient<BacklogRecord>].self, forKey: .backlog)) ?? nil)?.compactMap(\.value) ?? []
        scheduled = (try? values.decode([TendLenient<ScheduledStart>].self, forKey: .scheduled))?.compactMap(\.value) ?? []
        counts = (try? values.decodeIfPresent(BoardCounts.self, forKey: .counts)) ?? nil
        turnTargeting = (try? values.decode(Bool.self, forKey: .turnTargeting)) ?? false
        olderSuggestions = (try? values.decode(Bool.self, forKey: .olderSuggestions)) ?? false
        bulkOlder = (try? values.decode(Bool.self, forKey: .bulkOlder)) ?? false
        reviewedMarks = (try? values.decodeIfPresent(Bool.self, forKey: .reviewedMarks)) ?? nil ?? false
        let remoteApprovals = (try? values.decodeIfPresent(Bool.self, forKey: .remoteApprovals)) ?? nil ?? false
        self.remoteApprovals = remoteApprovals
        // The lanes are the board: without them this is not a board.
        let raw = try values.decode(RawLanes.self, forKey: .lanes)
        let local = Dictionary(decisionHosts.map { ($0.alias, $0.local) }, uniquingKeysWith: { first, _ in first })
            .merging(hosts.map { ($0.alias, $0.local) }, uniquingKeysWith: { first, _ in first })
        let nodes = Dictionary(decisionHosts.compactMap { host in host.nodeID.map { (host.alias, $0) } }, uniquingKeysWith: { first, _ in first })
        // Where an approval card is approved or declined from here.
        let approvers = Set(decisionHosts.filter { $0.local || ($0.control && $0.ownerApprovals && remoteApprovals) }.map(\.alias))
        var lanes: [Lane: [BoardGroup]] = [:]
        var undecoded: [Lane: Int] = [:]
        var cantAnswer: [PendingDecision] = []
        var fyi: [PendingDecision] = []
        var fyiUndecoded = 0
        var older: [BoardItem] = []
        func items(_ lane: RawLane?) -> [BoardItem] {
            (lane?.groups ?? []).flatMap { group in
                (group.items ?? []).compactMap { entry in
                    if case .unit(let unit) = entry.item { return .unit(unit) }
                    return entry.decision(local: local, nodes: nodes, approvers: approvers).map(BoardItem.decision)
                }
            }
        }
        deferred = items(raw.deferred)
        waitingOnYou = items(raw.waitingOnYou)
        needsAccount = items(raw.needsAccount)
        // FYI first: a question in Your turn that says it only tells (an
        // in-between tendd) joins these, after them.
        for group in raw.fyi?.groups ?? [] {
            for entry in group.items ?? [] {
                guard let decision = entry.decision(local: local, nodes: nodes, approvers: approvers, fyi: true) else {
                    fyiUndecoded += 1
                    continue
                }
                // Listed under FYI: it only tells, whatever it says.
                if decision.fyi { fyi.append(decision) } else { fyiUndecoded += 1 }
            }
        }
        for (lane, rawLane) in [(Lane.yourTurn, raw.needsYou), (.inProgress, raw.running), (.finished, raw.finished)] {
            var groups: [BoardGroup] = []
            for group in rawLane?.groups ?? [] {
                var items: [BoardItem] = []
                for entry in group.items ?? [] {
                    switch entry.item {
                    case .unit(let unit):
                        items.append(.unit(unit))
                    case .decision:
                        guard let decision = entry.decision(local: local, nodes: nodes, approvers: approvers, fyi: lane == .yourTurn ? nil : false) else { continue }
                        // Questions nobody can answer leave Your turn for
                        // their own group; so does what only tells.
                        if lane == .yourTurn, decision.unanswerable != nil {
                            cantAnswer.append(decision)
                        } else if decision.fyi {
                            fyi.append(decision)
                        } else if lane == .yourTurn, decision.older {
                            older.append(.decision(decision))
                        } else {
                            items.append(.decision(decision))
                        }
                    case nil:
                        undecoded[lane, default: 0] += 1
                    }
                }
                if !items.isEmpty || group.items?.isEmpty != false {
                    groups.append(BoardGroup(project: group.project, system: group.system ?? false, items: items, projectID: group.projectID))
                }
            }
            lanes[lane] = groups
        }
        self.older = older
        self.lanes = lanes
        self.undecoded = undecoded
        self.cantAnswer = cantAnswer
        self.fyi = fyi
        self.fyiUndecoded = fyiUndecoded
    }

    /// FYI: what only tells, below Your turn and outside its number, in
    /// the board's order. Seen clears one.
    private(set) var fyi: [PendingDecision]
    /// FYI entries this app could not read.
    let fyiUndecoded: Int

    /// FYI's number: tendd's, else what is listed.
    var fyiCount: Int { counts?.fyi ?? (fyi.count + fyiUndecoded) }

    /// The same board without these FYIs (a Seen tendd confirmed, not yet
    /// off the board): their rows go and the count drops with them.
    func hidingFYI(_ ids: Set<String>) -> DeviceHome {
        let hidden = fyi.filter { ids.contains($0.id) }.count
        guard hidden > 0 else { return self }
        var copy = self
        copy.fyi = fyi.filter { !ids.contains($0.id) }
        if var counts = copy.counts {
            counts.fyi = counts.fyi.map { max(0, $0 - hidden) }
            copy.counts = counts
        }
        return copy
    }

    /// Finished's one "Earlier" row: tendd's `finished_earlier`, else the
    /// units this app folded there.
    func earlierCount(_ folded: FoldedLane) -> Int {
        counts?.finishedEarlier ?? folded.earlier.count
    }

    /// Your turn's Can't be answered group, in the queue's order.
    let cantAnswer: [PendingDecision]

    /// Its count: tendd's, or every host's exact count, never less than
    /// listed.
    var cantAnswerCount: Int {
        counts?.cantAnswer ?? Self.cantAnswerFloor(
            listed: cantAnswer.map(\.host),
            exact: decisionHosts.map { ($0.alias, $0.unanswerableCount) }
        )
    }

    /// Per host, its exact count but never less than it lists; summed. A
    /// host's exact count speaks only for that host.
    static func cantAnswerFloor(listed: [String], exact: [(String, Int)]) -> Int {
        var listedBy: [String: Int] = [:]
        for host in listed { listedBy[host, default: 0] += 1 }
        var exactBy: [String: Int] = [:]
        for (host, count) in exact { exactBy[host] = max(exactBy[host] ?? 0, count) }
        return Set(listedBy.keys).union(exactBy.keys).reduce(0) { sum, host in
            sum + max(listedBy[host] ?? 0, exactBy[host] ?? 0)
        }
    }

    var mineCount: Int { (items(.yourTurn) + older).count(where: \.mine) }

    /// A lane's number (COUNTS.md): tendd's `counts` as given; without
    /// them, what the lane lists, folded units included and reviewed ones
    /// left out. Decided history is never counted.
    func count(_ lane: Lane) -> Int {
        switch lane {
        case .backlog: backlog.count
        case .scheduled: scheduled.count
        case .yourTurn: counts?.yourTurn ?? (listedCount(.yourTurn) + older.count)
        case .inProgress: counts?.inProgress ?? listedCount(.inProgress)
        // Finished's header counts only its main list (COUNTS.md).
        case .finished: counts?.finishedShown ?? mainCount(.finished)
        }
    }

    /// What a lane's main list shows: what `FoldedLane` leaves outside its
    /// fold rows.
    func mainCount(_ lane: Lane) -> Int {
        FoldedLane(self, lane: lane).groups.reduce(0) { sum, group in
            sum + group.items.filter { item in
                if case .unit = item { return true }
                return false
            }.count
        }
    }

    /// What a lane lists, the folded units included, the reviewed left out
    /// (Your turn never folds). Can't be answered is never in it.
    func listedCount(_ lane: Lane) -> Int {
        items(lane).filter { item in
            if lane != .yourTurn, case .unit(let unit) = item { return !unit.reviewed }
            return true
        }.count
    }

    /// "Show N reviewed": tendd's count when it read the Looks Good marks,
    /// otherwise the reviewed units listed.
    func reviewedCount(_ lane: Lane) -> Int {
        let listed = items(lane).filter { if case .unit(let unit) = $0 { unit.reviewed } else { false } }.count
        guard lane == .finished, reviewedMarks, let told = counts?.reviewed else { return listed }
        return told
    }

    /// Whether more may need the person than Your turn's number says:
    /// partial when either tendd (`coverage`) or this app says so. This
    /// app says so for a queue not read whole or an entry it could not
    /// read, whatever tendd's coverage is.
    var yourTurnMayBeMore: Bool {
        let client = !coverageKnown || (undecoded[.yourTurn] ?? 0) > 0
            || decisionHosts.contains { $0.truncated || !$0.unavailable.isEmpty }
        return serverPartial || client
    }

    /// tendd said its decision queues were not all read whole.
    var serverPartial: Bool { counts?.coverage.map { $0 != "complete" } ?? false }

    /// Whether this board still shows a unit in Finished, not set aside,
    /// with this review key: a mark made here for that result is not
    /// confirmed yet. Reviewed, another key or the unit gone ends it.
    func awaitsMark(id: String, key: String) -> Bool {
        items(.finished).contains { item in
            if case .unit(let unit) = item { return unit.id == id && unit.reviewKey == key && !unit.reviewed }
            return false
        }
    }

    /// The board with this device's confirmed Looks Good marks (unit id
    /// to review key) held on it until the board itself says so: each
    /// such unit reads as reviewed, and tendd's counts move it from
    /// Finished to reviewed.
    func holding(_ marks: [String: String]) -> DeviceHome {
        guard !marks.isEmpty else { return self }
        var copy = self
        var moved = 0
        // The row each held unit leaves, in FoldedLane's precedence.
        var (shown, older, stale) = (0, 0, 0)
        copy.lanes[.finished] = (lanes[.finished] ?? []).map { group in
            BoardGroup(project: group.project, system: group.system, items: group.items.map { item in
                guard case .unit(var unit) = item, !unit.reviewed, let key = unit.reviewKey, marks[unit.id] == key else { return item }
                unit.reviewed = true
                moved += 1
                if !unit.probableHelper, !unit.emptySession {
                    if unit.ageGroup == "stale" { stale += 1 } else if !unit.recent { older += 1 } else { shown += 1 }
                }
                return .unit(unit)
            }, projectID: group.projectID)
        }
        if moved > 0, var counts = copy.counts {
            counts.finished = counts.finished.map { max(0, $0 - moved) }
            counts.finishedShown = counts.finishedShown.map { max(0, $0 - shown) }
            counts.finishedOlder = counts.finishedOlder.map { max(0, $0 - older) }
            counts.finishedStale = counts.finishedStale.map { max(0, $0 - stale) }
            counts.finishedEarlier = counts.finishedEarlier.map { max(0, $0 - older - stale) }
            counts.reviewed = counts.reviewed.map { $0 + moved }
            copy.counts = counts
        }
        return copy
    }

    /// Every item in a lane, in order.
    func items(_ lane: Lane) -> [BoardItem] { (lanes[lane] ?? []).flatMap(\.items) }

    var overdue: [BoardItem] {
        items(.yourTurn).filter { item in
            if case .decision(let decision) = item { return decision.overdue }
            return false
        }
    }

    var decisions: [PendingDecision] {
        (items(.yourTurn) + older).compactMap { if case .decision(let d) = $0 { d } else { nil } }
    }

    /// Every decision the board lists, in any lane.
    var allDecisions: [PendingDecision] {
        (Lane.board.flatMap(items) + older + deferred + waitingOnYou).compactMap { if case .decision(let d) = $0 { d } else { nil } }
    }

    /// "Nothing needs you" only when nothing is listed, Your turn's
    /// number is 0, and coverage is complete by tendd's word and this
    /// app's own reading: every host's queue read in full, every entry
    /// decoded.
    var allClear: Bool {
        items(.yourTurn).isEmpty && older.isEmpty && deferred.isEmpty && needsAccount.isEmpty && waitingOnYou.isEmpty
            && count(.yourTurn) == 0 && !yourTurnMayBeMore
    }
}

/// A lane after the Mac's folds (outside Your turn): possible helpers,
/// empty sessions and units idle over a day ("Earlier") each behind their
/// own button, reviewed results behind "Show N reviewed".
struct FoldedLane: Sendable {
    var groups: [BoardGroup] = []
    var helpers: [BoardUnit] = []
    var empty: [BoardUnit] = []
    /// Idle over a day: tendd's `older` and `stale` in one row, folded,
    /// never closed.
    var earlier: [BoardUnit] = []
    var reviewed: [BoardUnit] = []
    /// What the lane lists: everything but the reviewed, folded units
    /// included (`DeviceHome.listedCount`).
    var count = 0

    init(_ board: DeviceHome, lane: Lane) {
        for group in board.lanes[lane] ?? [] {
            var shown: [BoardItem] = []
            for item in group.items {
                guard lane != .yourTurn, case .unit(let unit) = item else {
                    shown.append(item)
                    continue
                }
                if unit.reviewed { reviewed.append(unit) }
                else if unit.probableHelper { helpers.append(unit) }
                else if unit.emptySession { empty.append(unit) }
                else if unit.ageGroup == "stale" || !unit.recent { earlier.append(unit) }
                else { shown.append(item) }
            }
            if !shown.isEmpty { groups.append(BoardGroup(project: group.project, system: group.system, items: shown, projectID: group.projectID)) }
        }
        count = board.listedCount(lane)
    }
}
