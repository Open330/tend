// Fleet Home: the fleet as units of work rather than as agents.
//
// A managed Work is one unit; an agent started on its own is wrapped in a
// one-stage unit, so nothing running is missing from the board. Each unit
// sits in the lane of whoever holds the ball: the person (a decision or a
// review), the agents (running), or nobody (finished, waiting for the next
// instruction).
import Foundation

enum FleetLane: Int, CaseIterable, Identifiable, Sendable {
    case needsYou
    case running
    case finished

    var id: Int { rawValue }

    var title: String {
        switch self {
        case .needsYou: String(localized: "Your turn")
        case .running: String(localized: "In progress")
        case .finished: String(localized: "Recent activity")
        }
    }
}

extension FleetBoard {
    /// Units that changed lane since `previous`, with the lane each came
    /// from. A unit new to the board did not move.
    static func laneMoves(previous: [String: FleetLane], current: [FleetWork]) -> [String: FleetLane] {
        var moves: [String: FleetLane] = [:]
        for work in current {
            if let before = previous[work.id], before != work.lane { moves[work.id] = before }
        }
        return moves
    }

    /// Every agent in the unit, helpers included, that waits on the person,
    /// most urgent first. The focus answers on the card; the others answer
    /// from their own row in the inspector.
    static func waiting(_ work: FleetWork, now: Date = .now) -> [TendHostedAgent] {
        (work.agents + work.helpers)
            .filter { $0.agent.status(at: now).needsAttention }
            .sorted { $0.agent.status(at: now).priority < $1.agent.status(at: now).priority }
    }
}

struct FleetWorkStage: Hashable, Sendable {
    enum State: Hashable, Sendable {
        case done
        case running
        case needsYou
        case waiting
    }

    let name: String
    /// Who does the stage, e.g. "claude · jiun-mini"; the program alone
    /// before an agent was spawned for it.
    let owner: String
    let state: State
    /// The agent kind (or, before an agent exists, the program) doing the
    /// stage, for its logo.
    var kind: String? = nil
}

struct FleetWork: Identifiable, Sendable {
    enum Source: Hashable, Sendable {
        case work(TendWorkIdentity)
        case agent(String)
    }

    let source: Source
    let title: String
    /// The last path component of the working directory.
    let repo: String?
    var project: String? {
        if case .work(let identity) = source, !identity.workspaceID.isEmpty { return identity.workspaceID }
        return repo
    }
    var checkoutProjectID: String? = nil
    var projectID: String? {
        if case .work(let identity) = source {
            return identity.workspaceID.isEmpty ? checkoutProjectID ?? id : identity.workspaceID
        }
        return project
    }
    var lane: FleetLane
    let stages: [FleetWorkStage]
    /// One line: the question for the person, or what is happening now.
    var headline: String
    /// When the unit entered its current state (the oldest wait first).
    var since: Date?
    let agents: [TendHostedAgent]
    /// The agent to open for this unit: the one that needs the person, or
    /// the one doing the current stage.
    var focus: TendHostedAgent?
    /// A limit the configured policy will handle on its own.
    var handledLimit: Bool
    /// Changes whenever any agent of the unit or its pipeline moves on, so
    /// a mark made on one version of the unit never covers a later one.
    var revision: String = ""
    var hasLocalRun = false
    /// The host whose tendd holds the Work's record and Run, when known for
    /// certain (`TendWorkGroup.ownerHost`). Finishing writes go only there.
    var ownerHost: TendFleetHostIdentity? = nil
    /// Every host with a Run of this name (`TendWorkGroup.runHosts`).
    var runHosts: [TendFleetHostIdentity] = []
    /// The latest moment any of the unit's agents changed state: when a
    /// finished unit finished, whichever agent the card names.
    var lastChange: Date?
    /// The newest last turn of its agents and helpers
    /// (`FleetBoard.lastTurn`): what Finished ages a unit by.
    var lastTurn: Date?
    /// Sessions other agents started to help with this unit (peer
    /// requests), folded under it rather than shown as units of their own.
    var helpers: [TendHostedAgent] = []
    /// An agent working on someone's peer request whose requester is gone.
    var isOrphanHelper = false
    /// An agent whose prompt looks like a typed hand-over of a tend
    /// request: probably a helper, but unconfirmed, so it keeps its own
    /// card and only folds behind a lane's "possible helpers" row.
    var isProbableHelper = false
    /// A session that was opened but never given anything: no prompt, no
    /// response, no recap. It folds behind a lane's "empty sessions" row.
    var isEmptySession = false

    /// The timestamp shared by the Finished card label and age groups.
    var finishedTime: Date? { lastTurn ?? lastChange ?? since }

    var id: String {
        switch source {
        case .work(let identity): "work:\(identity.id)"
        case .agent(let id): "agent:\(id)"
        }
    }

    /// Every host the unit runs on, its helpers' included, so a host filter
    /// never hides a helper's question.
    var hostAliases: [String] {
        Array(Set((agents + helpers).map(\.host.alias))).sorted()
    }

    /// The products doing the unit's stages, one each in stage order, for
    /// the card's logos. Spelled as one program, so `claude_code` and a
    /// planned `claude` stage count once.
    var agentKinds: [String] {
        var seen = Set<String>()
        return stages.compactMap(\.kind).filter { kind in
            seen.insert(TendAgentProgram(configValue: kind)?.rawValue ?? kind).inserted
        }
    }

    /// Where the Work's record may be: its owner when known, else each
    /// host with a Run of its name and each host one of its own agents
    /// (not a helper) runs on. Ask them which
    /// holds it (`task_finish` status) before sending a write anywhere.
    var ownerCandidates: [TendFleetHostIdentity] {
        if let ownerHost { return [ownerHost] }
        var seen = Set<String>()
        return (runHosts + agents.map(\.host))
            .filter { seen.insert($0.alias).inserted }
            .sorted { $0.alias < $1.alias }
    }

    /// The hosts behind `hostAliases`, one each, in the same order.
    var hosts: [TendFleetHostIdentity] {
        var seen = Set<String>()
        return (agents + helpers).map(\.host)
            .filter { seen.insert($0.alias).inserted }
            .sorted { $0.alias < $1.alias }
    }

    /// The stage to name on a card. Stages form a dependency graph, not a
    /// line, so the one that needs the person wins, then one that is running,
    /// then the first still waiting, else the last.
    var currentStageIndex: Int? {
        guard !stages.isEmpty else { return nil }
        return stages.firstIndex { $0.state == .needsYou }
            ?? stages.firstIndex { $0.state == .running }
            ?? stages.firstIndex { $0.state != .done }
            ?? stages.count - 1
    }

    var doneStageCount: Int { stages.filter { $0.state == .done }.count }
}

enum FleetBoard {
    /// The agents Home is built from: every one not stopped, what needs the
    /// person first, then this host's, then by host and session.
    static func homeAgents(_ snapshot: TendExecutionSnapshot, now: Date = .now) -> [TendHostedAgent] {
        snapshot.hostedAgents
            .filter { $0.agent.state != "stopped" }
            .sorted { left, right in
                let leftPriority = left.agent.status(at: now).priority
                let rightPriority = right.agent.status(at: now).priority
                if leftPriority != rightPriority { return leftPriority < rightPriority }
                if left.host.local != right.host.local { return left.host.local }
                if left.host.alias != right.host.alias { return left.host.alias < right.host.alias }
                return left.agent.agentSessionID < right.agent.agentSessionID
            }
    }

    static func works(groups: [TendWorkGroup], agents: [TendHostedAgent], now: Date = .now) -> [FleetWork] {
        let managedIDs = Set(groups.flatMap { $0.participants.map(\.id) })
        let live = agents.filter { $0.agent.state != "stopped" }
        // Helper sessions fold under the root of their request chain.
        let index = HelperIndex(agents: live)
        var helpersByRoot: [String: [TendHostedAgent]] = [:]
        var foldedIDs = Set<String>()
        for hosted in live where !managedIDs.contains(hosted.id) {
            guard let root = index.root(of: hosted.id) else { continue }
            helpersByRoot[root, default: []].append(hosted)
            foldedIDs.insert(hosted.id)
        }
        let managed = groups.map { group in
            attach(helpers: group.participants.flatMap { helpersByRoot[$0.id] ?? [] }, to: work(for: group, now: now), now: now)
        }
        let solo = live.indices
            .filter { !managedIDs.contains(live[$0].id) && !foldedIDs.contains(live[$0].id) }
            .map { position in
                let hosted = live[position]
                var unit = attach(helpers: helpersByRoot[hosted.id] ?? [], to: work(for: hosted, now: now), now: now)
                unit.isOrphanHelper = index.isHelper(hosted.id)
                unit.isProbableHelper = index.request(at: position)?.confirmed == false
                unit.isEmptySession = unit.helpers.isEmpty && isEmpty(hosted.agent)
                return unit
            }
        return (managed + solo).sorted(by: order)
    }

    /// Opened and never used: nothing asked, nothing answered.
    static func isEmpty(_ agent: TendAgent) -> Bool {
        let blank: (String?) -> Bool = { ($0 ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
        return blank(agent.lastPrompt) && blank(agent.lastResponse) && blank(agent.recap)
    }

    // MARK: - Helper sessions

    /// Who sent the peer request an agent is working on, read from the
    /// envelope tend delivers it in.
    struct HelperRequest: Equatable, Sendable {
        /// The requester's agent session, when the envelope names it.
        var sessionID: String?
        /// The requester's `name@%pane` label.
        var label: String?
        /// Delivered by tend (an envelope it writes), so who asked is known.
        /// A hand-over an agent typed is only a hint: nothing says who wrote
        /// it, so it never makes the agent part of another unit.
        var confirmed = true
    }

    /// The peer request in an agent's latest prompt, in any of the forms
    /// it arrives in:
    /// - `[tend] Claimed; …` with its JSON record (the requester's session);
    /// - `[tend:req_…] Review from codex@%39. …` (the requester's pane);
    /// - `[tend:req_…] New Review request via … representing claude@%22`;
    /// - a prompt an agent typed that names a request (`req_…`) and its own
    ///   pane, e.g. `Main Claude %48 요청 req_… 를 claim하고 …`.
    /// A reply notice (`… Completed reply from … is ready`) goes to the
    /// requester and a console dispatch comes from a person: neither makes
    /// the agent a helper.
    static func helperRequest(_ agent: TendAgent) -> HelperRequest? {
        guard let raw = agent.lastPrompt else { return nil }
        let prompt = String(raw.drop(while: \.isWhitespace))
        if prompt.hasPrefix("[tend] Claimed;") {
            guard let start = prompt.range(of: "--- peer request ---\n"),
                  let end = prompt.range(of: "\n--- end peer request ---", range: start.upperBound..<prompt.endIndex),
                  let data = String(prompt[start.upperBound..<end.lowerBound]).data(using: .utf8),
                  let record = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let from = record["from"] as? [String: Any] else { return nil }
            let request = HelperRequest(sessionID: from["agent_session_id"] as? String, label: from["label"] as? String)
            return request.sessionID == nil && request.label == nil ? nil : request
        }
        let firstLine = prompt.split(separator: "\n", maxSplits: 1).first.map(String.init) ?? ""
        if (firstLine.hasPrefix("[tend:req_") || firstLine.hasPrefix("[tend:xreq_")) {
            if firstLine.contains("Completed reply") || firstLine.contains("replies are ready") { return nil }
            for marker in ["representing ", " from "] {
                if let range = firstLine.range(of: marker),
                   let label = firstLine[range.upperBound...]
                       .split(whereSeparator: \.isWhitespace).first
                       .map({ String($0).trimmingCharacters(in: CharacterSet(charactersIn: ",.;()")) }),
                   label.contains("@%") {
                    return HelperRequest(sessionID: nil, label: label)
                }
            }
            return nil
        }
        if firstLine.hasPrefix("[") { return nil }
        // Typed by an agent handing over a tend request: only a prompt that
        // tells the agent to claim it (`tend msg accept req_…`/`xreq_…`/`dispatch-…`/`xdispatch-…` or
        // `tend_inbox(request_id=…)`) counts, not one that merely mentions
        // a request or a pane.
        guard firstLine.range(of: #"(tend msg accept|tend_inbox\(request_id=\"?)\s*(x?req_[0-9a-f]{8,}_[0-9a-f]+|x?dispatch-[0-9a-f]{8})"#, options: .regularExpression) != nil,
              let pane = firstLine.range(of: #"(?<![A-Za-z0-9])%[0-9]+(?![0-9A-Fa-f])"#, options: .regularExpression) else { return nil }
        return HelperRequest(sessionID: nil, label: "agent@\(firstLine[pane])", confirmed: false)
    }

    /// Who asked whom for help, worked out once per board: each prompt is
    /// parsed once, requesters are looked up through indexes, and chain
    /// roots are memoized.
    struct HelperIndex {
        private var parent: [String: String] = [:]
        private var helpers: Set<String> = []
        private var roots: [String: String] = [:]
        /// Each agent's peer request, parsed once per build, by position
        /// in `agents` (two rows can share an id).
        private var requests: [HelperRequest?] = []

        init(agents: [TendHostedAgent]) {
            var bySession: [String: [TendHostedAgent]] = [:]
            var byPane: [String: [TendHostedAgent]] = [:]
            for hosted in agents {
                bySession[hosted.agent.agentSessionID, default: []].append(hosted)
                if let pane = hosted.pane {
                    byPane[Self.paneKey(hosted.host.alias, pane.endpointSocket, pane.paneID), default: []].append(hosted)
                }
            }
            requests = agents.map { FleetBoard.helperRequest($0.agent) }
            for (hosted, request) in zip(agents, requests) {
                guard let request, request.confirmed else { continue }
                helpers.insert(hosted.id)
                let candidates: [TendHostedAgent]
                if let session = request.sessionID {
                    // The envelope names the requester: that session or none,
                    // never whoever took over its pane.
                    candidates = bySession[session] ?? []
                } else if let label = request.label, let at = label.lastIndex(of: "@"), let pane = hosted.pane {
                    // A pane label is local to the helper's own tmux server.
                    let paneID = String(label[label.index(after: at)...])
                    candidates = byPane[Self.paneKey(hosted.host.alias, pane.endpointSocket, paneID)] ?? []
                } else {
                    candidates = []
                }
                let others = candidates.filter { $0.id != hosted.id }
                if others.count == 1, let requester = others.first { parent[hosted.id] = requester.id }
            }
            // Each chain is walked once: a helper folds to the first agent
            // up its chain that asked nobody; a loop folds nowhere.
            for id in helpers where roots[id] == nil {
                guard parent[id] != nil else { continue }
                var chain = [id]
                var seen: Set<String> = [id]
                var current = id
                var result: String?
                while let next = parent[current] {
                    guard seen.insert(next).inserted else { result = nil; break }
                    if let known = roots[next] { result = known; break }
                    if parent[next] == nil { result = next; break }
                    chain.append(next)
                    current = next
                }
                if let result {
                    for member in chain { roots[member] = result }
                }
            }
        }

        private static func paneKey(_ host: String, _ socket: String?, _ pane: String) -> String {
            "\(host)|\(socket ?? "")|\(pane)"
        }

        /// Whether the agent is working on someone's peer request.
        func isHelper(_ id: String) -> Bool { helpers.contains(id) }

        /// The peer request of the agent at `position` in the agents the
        /// index was built from, as `FleetBoard.helperRequest` reads it.
        func request(at position: Int) -> HelperRequest? {
            requests.indices.contains(position) ? requests[position] : nil
        }

        /// Where a helper folds: the first agent up its chain that asked
        /// nobody. Nil for an agent that is not helping, one whose
        /// requester cannot be found, or a chain that loops.
        func root(of id: String) -> String? { roots[id] }
    }

    /// A unit with its helpers folded in: a helper that needs the person
    /// brings the unit to Your turn with its question; a working helper
    /// keeps a finished unit in progress (it waits on the helper).
    static func attach(helpers: [TendHostedAgent], to work: FleetWork, now: Date) -> FleetWork {
        guard !helpers.isEmpty else { return work }
        var unit = work
        unit.helpers = helpers
        unit.revision += ";" + revision(agents: helpers, run: nil)
        unit.lastChange = [work.lastChange, latestChange(helpers)].compactMap { $0 }.max()
        unit.lastTurn = [work.lastTurn, latestTurn(helpers)].compactMap { $0 }.max()
        unit.handledLimit = work.handledLimit || helpers.contains { isHandledLimit($0.agent, now: now) }
        if unit.lane != .needsYou,
           let asking = helpers
               .filter({ $0.agent.status(at: now).needsAttention })
               .sorted(by: { $0.agent.status(at: now).priority < $1.agent.status(at: now).priority })
               .first {
            unit.lane = .needsYou
            unit.focus = asking
            unit.headline = "\(owner(asking)): \(question(for: asking.agent, now: now))"
            unit.since = TendUsageTimestamp.parse(asking.agent.stateEnteredAt ?? asking.agent.lastActivityAt)
        } else if unit.lane == .finished,
                  let working = helpers.first(where: {
                      stageState(aliasStatus: nil, agent: $0.agent, now: now) == .running
                  }) {
            unit.lane = .running
            unit.headline = String(localized: "Waiting on \(owner(working)): \(statusLine(for: working.agent, now: now))")
            unit.since = TendUsageTimestamp.parse(working.agent.stateEnteredAt ?? working.agent.lastActivityAt)
        }
        return unit
    }

    /// Lanes in board order (Your turn, In progress, Finished). Your turn
    /// waits longest first, by when the unit started waiting; In progress
    /// shows the latest change first, Finished the latest finish (its last
    /// turn), the same time each card shows.
    static func order(_ lhs: FleetWork, _ rhs: FleetWork) -> Bool {
        if lhs.lane != rhs.lane { return lhs.lane.rawValue < rhs.lane.rawValue }
        let left = sortTime(lhs)
        let right = sortTime(rhs)
        if left != right { return lhs.lane == .needsYou ? left < right : left > right }
        return lhs.id < rhs.id
    }

    /// The moment a unit is ordered by in its lane: the time its card shows
    /// (`shownTime`, tendd's `Unit::shown_time`). Unknown sorts as oldest.
    static func sortTime(_ work: FleetWork) -> Date {
        shownTime(work) ?? .distantPast
    }

    // MARK: - Managed Work

    static func work(for group: TendWorkGroup, now: Date) -> FleetWork {
        let stages = stages(for: group, now: now)
        let lane = lane(for: stages)
        let attention = group.participants
            .filter { $0.agent.status(at: now).needsAttention }
            .sorted { $0.agent.status(at: now).priority < $1.agent.status(at: now).priority }
            .first
        let active = group.participants.first { $0.agent.status(at: now) == .working }
        // Keyed by the alias the desired agents use. A failure the limit
        // policy is handling is not a gate (see `stageState`).
        let handled = Set(group.participants
            .filter { isHandledLimit($0.agent, now: now) }
            .compactMap { group.desiredAgent(for: $0)?.alias })
        let blocked = group.pipelineRun?.aliases
            .filter { ($0.value.status == "blocked" || $0.value.status == "failed") && !handled.contains($0.key) }
            .sorted { $0.key < $1.key }
            .first
        let blockedAlias = blocked?.value
        // A blocked stage opens its own agent; with no agent for it, the
        // card offers Work Details rather than an unrelated branch's pane.
        let focus: TendHostedAgent?
        if let attention {
            focus = attention
        } else if let blockedAlias {
            focus = group.participants.first { group.desiredAgent(for: $0)?.alias == blocked?.key }
        } else {
            focus = active ?? group.participants.first
        }
        let headline: String
        if let attention {
            headline = question(for: attention.agent, now: now)
        } else if let blockedAlias {
            headline = blockedAlias.error.flatMap(firstLine)
                ?? String(localized: "Stage \(blocked?.key ?? blockedAlias.alias) is \(agentStateLabel(blockedAlias.status))")
        } else if let focus {
            headline = statusLine(for: focus.agent, now: now)
        } else {
            headline = String(localized: "Waiting for its agents to start")
        }
        return FleetWork(
            source: .work(group.identity),
            title: group.title,
            repo: group.cwd.flatMap(repoName),
            checkoutProjectID: group.cwd.map { path in
                let host = group.ownerHost ?? group.participants.first?.host
                return "checkout:\(host?.alias ?? "")\u{0}\(path)"
            },
            lane: lane,
            stages: stages,
            headline: headline,
            since: focus.flatMap { TendUsageTimestamp.parse($0.agent.stateEnteredAt ?? $0.agent.lastActivityAt) },
            agents: group.participants,
            focus: focus,
            handledLimit: group.participants.contains { isHandledLimit($0.agent, now: now) },
            revision: revision(agents: group.participants, run: group.pipelineRun),
            hasLocalRun: group.pipelineRun != nil,
            ownerHost: group.ownerHost,
            runHosts: group.runHosts,
            lastChange: latestChange(group.participants),
            lastTurn: latestTurn(group.participants)
        )
    }

    static func stages(for group: TendWorkGroup, now: Date) -> [FleetWorkStage] {
        if let run = group.pipelineRun, !run.desired.isEmpty {
            let planned = run.desired.map { desired in
                let participant = group.participants.first { group.desiredAgent(for: $0)?.alias == desired.alias }
                let state = stageState(
                    aliasStatus: run.aliases[desired.alias]?.status,
                    agent: participant?.agent,
                    now: now
                )
                return FleetWorkStage(
                    name: desired.role.flatMap(nonEmpty) ?? desired.alias,
                    owner: participant.map(owner) ?? desired.program,
                    state: state,
                    kind: participant?.agent.kind ?? desired.program
                )
            }
            // An agent stamped with the Work but outside the pipeline (an ad hoc
            // peer or reviewer) is a stage of its own, so its question or its
            // activity still decides the lane.
            let extra = group.participants
                .filter { group.desiredAgent(for: $0) == nil }
                .map { adHocStage(for: $0, now: now) }
            return planned + extra
        }
        return group.participants.map { adHocStage(for: $0, now: now) }
    }

    private static func adHocStage(for participant: TendHostedAgent, now: Date) -> FleetWorkStage {
        FleetWorkStage(
            name: participant.pane?.agentRole.flatMap(nonEmpty)
                ?? participant.pane?.agentAlias.flatMap(nonEmpty)
                ?? kindName(participant.agent.kind),
            owner: owner(participant),
            state: stageState(aliasStatus: nil, agent: participant.agent, now: now),
            kind: participant.agent.kind
        )
    }

    static func stageState(aliasStatus: String?, agent: TendAgent?, now: Date) -> FleetWorkStage.State {
        stageState(aliasStatus: aliasStatus, status: agent?.status(at: now), agentState: agent?.state)
    }

    /// The pipeline's durable gates outrank live activity: a blocked or
    /// failed stage stays in front of the person even while its agent keeps
    /// working, and a done stage is never demoted (the daemon does not demote
    /// it either). The one exception is a rate limit the policy covers: the
    /// daemon reports the 429 as a failed stage, but the policy resumes it,
    /// so it is still running. Live state decides everything else.
    static func stageState(aliasStatus: String?, status: TendAgentStatus?, agentState: String?) -> FleetWorkStage.State {
        if case .limited(let cap) = status, cap.covered { return aliasStatus == "done" ? .done : .running }
        if aliasStatus == "blocked" || aliasStatus == "failed" { return .needsYou }
        if status?.needsAttention == true { return .needsYou }
        if aliasStatus == "done" { return .done }
        switch status {
        case .working, .limited: return .running
        case .done: return .done
        default: break
        }
        if aliasStatus == "running" || aliasStatus == "working" || aliasStatus == "starting" { return .running }
        // An idle agent finished its turn; a stage with no agent yet waits.
        if agentState == "idle" { return .done }
        return .waiting
    }

    static func lane(for stages: [FleetWorkStage]) -> FleetLane {
        if stages.contains(where: { $0.state == .needsYou }) { return .needsYou }
        if stages.isEmpty || stages.allSatisfy({ $0.state == .done }) { return .finished }
        return .running
    }

    // MARK: - An agent on its own

    static func work(for hosted: TendHostedAgent, now: Date) -> FleetWork {
        let agent = hosted.agent
        let status = agent.status(at: now)
        let stage = FleetWorkStage(
            name: kindName(agent.kind),
            owner: owner(hosted),
            state: stageState(aliasStatus: nil, agent: agent, now: now),
            kind: agent.kind
        )
        let lane = lane(for: [stage])
        let title = agent.aiTitle.flatMap(nonEmpty)
            ?? agent.lastPrompt.flatMap(promptTitle)
            ?? String(localized: "\(kindName(agent.kind)) on \(hosted.host.alias)")
        return FleetWork(
            source: .agent(hosted.id),
            title: title,
            repo: (hosted.pane?.currentPath).flatMap(nonEmpty).flatMap(repoName) ?? agent.cwd.flatMap(repoName),
            lane: lane,
            stages: [stage],
            headline: status.needsAttention ? question(for: agent, now: now) : statusLine(for: agent, now: now),
            since: TendUsageTimestamp.parse(agent.stateEnteredAt ?? agent.lastActivityAt),
            agents: [hosted],
            focus: hosted,
            handledLimit: isHandledLimit(agent, now: now),
            revision: revision(agents: [hosted], run: nil),
            lastChange: latestChange([hosted]),
            lastTurn: latestTurn([hosted])
        )
    }

    static func latestChange(_ agents: [TendHostedAgent]) -> Date? {
        agents.compactMap { TendUsageTimestamp.parse($0.agent.stateEnteredAt ?? $0.agent.lastActivityAt) }.max()
    }

    /// An agent's last turn: its last prompt or response, whichever is
    /// later, else when it started. Not `stateEnteredAt`, which hooks reset
    /// on agents idle for days (tendd's `turn_time`).
    static func lastTurn(_ agent: TendAgent) -> Date? {
        let turn = [agent.lastPromptAt, agent.lastResponseAt].compactMap(TendUsageTimestamp.parse).max()
        return turn ?? TendUsageTimestamp.parse(agent.startedAt)
    }

    static func latestTurn(_ agents: [TendHostedAgent]) -> Date? {
        agents.compactMap { lastTurn($0.agent) }.max()
    }

    /// Every agent's session, state and state entry, plus the pipeline's
    /// generation and stage statuses.
    static func revision(agents: [TendHostedAgent], run: TendPipelineRun?) -> String {
        var parts = agents
            .map { "\($0.id)|\($0.agent.state)|\($0.agent.stateEnteredAt ?? $0.agent.lastActivityAt ?? "")" }
            .sorted()
        if let run {
            parts.append("gen:\(run.generation)")
            parts += run.aliases.map { "\($0.key)=\($0.value.status)" }.sorted()
        }
        return parts.joined(separator: ";")
    }

    // MARK: - Wording

    /// A prompt as a card title: tend's delivery notices and Claude's
    /// background-task blocks read as what they are, not as their markup.
    static func promptTitle(_ prompt: String) -> String? {
        let text = String(prompt.drop(while: \.isWhitespace))
        if text.hasPrefix("<task-notification>") {
            if let start = text.range(of: "<summary>"), let end = text.range(of: "</summary>", range: start.upperBound..<text.endIndex) {
                return firstLine(String(text[start.upperBound..<end.lowerBound])).map { "⟳ \($0)" }
            }
            return String(localized: "⟳ Background task")
        }
        guard text.hasPrefix("[tend:"), let close = text.firstIndex(of: "]") else { return firstLine(text) }
        let rest = text[text.index(after: close)...].trimmingCharacters(in: .whitespaces)
        let line = rest.split(separator: "\n", maxSplits: 1).first.map(String.init) ?? rest
        // "Completed reply from codex@%13 (…) is ready. Read it …"
        if let range = line.range(of: #"(?:Completed )?reply from \S+"#, options: [.regularExpression, .caseInsensitive]) {
            let who = line[range].split(separator: " ").last.map(String.init) ?? ""
            return String(localized: "Reply from \(who) is ready")
        }
        // "Review from codex@%39. Read one: …" / "New task request via … representing console …"
        let sentence = line.split(separator: ".", maxSplits: 1).first.map(String.init) ?? line
        return firstLine(sentence)
    }

    /// What the agent asks of the person, in one line.
    static func question(for agent: TendAgent, now: Date) -> String {
        // The sentence its turn ended on; an idle row's notification is an
        // older, unrelated notice.
        if case .asked(let question) = agent.status(at: now) { return question }
        if let note = agent.lastNotification.flatMap(firstLine) {
            // A generic notice says nothing about the question; say what
            // kind of answer is wanted and where to see it.
            if isGenericNotice(note) {
                return agent.state == "waiting_choice" || note.lowercased().contains("askuserquestion")
                    ? String(localized: "Asks you to choose. Open to see the question.")
                    : String(localized: "Waits for your answer. Open to see the question.")
            }
            return noticeWords(note)
        }
        return agent.status(at: now).label(now: now)
    }

    /// A notice in the person's words: hooks report some waits only by the
    /// name of the tool.
    static func noticeWords(_ note: String) -> String {
        let text = note.trimmingCharacters(in: .whitespacesAndNewlines)
        if text.lowercased().hasPrefix("waiting on askuserquestion") { return String(localized: "Asks you to choose") }
        let permission = "codex permission:"
        guard text.lowercased().hasPrefix(permission) else { return note }
        let what = text.dropFirst(permission.count).trimmingCharacters(in: .whitespacesAndNewlines)
        return what.isEmpty ? String(localized: "Asks for permission") : String(localized: "Asks for permission: \(what)")
    }

    /// Notices that only say an agent waits, not what for.
    static func isGenericNotice(_ note: String) -> Bool {
        let lower = note.lowercased()
        return ["needs your permission", "waiting for your input", "approval required", "needs your attention", "waiting on askuserquestion"]
            .contains { lower.contains($0) }
    }

    /// What the agent is doing or did last, in one line.
    static func statusLine(for agent: TendAgent, now: Date) -> String {
        if let recap = agent.recap.flatMap(firstLine) { return recap }
        if let response = agent.lastResponse.flatMap(firstLine) { return response }
        return agent.status(at: now).label(now: now)
    }

    /// An agent of it goes on by itself when its background work finishes;
    /// not said again under a headline that is only that status.
    static func inBackground(_ work: FleetWork) -> Bool {
        if let status = work.focus?.agent.status, status.isBackground, status.label() == work.headline { return false }
        return work.lane != .needsYou && work.agents.contains { $0.agent.status.isBackground }
    }

    static func isHandledLimit(_ agent: TendAgent, now: Date) -> Bool {
        if case .limited(let cap) = agent.status(at: now) { return cap.covered }
        return false
    }

    static func owner(_ hosted: TendHostedAgent) -> String {
        "\(kindName(hosted.agent.kind)) · \(hosted.host.alias)"
    }

    static func kindName(_ kind: String) -> String {
        switch kind {
        case "claude_code", "claude": "claude"
        case "codex": "codex"
        default: kind.replacingOccurrences(of: "_", with: " ")
        }
    }

    static func repoName(_ path: String) -> String? {
        let trimmed = path.hasSuffix("/") ? String(path.dropLast()) : path
        return nonEmpty((trimmed as NSString).lastPathComponent)
    }

    static func firstLine(_ text: String) -> String? {
        let line = text.split(whereSeparator: \.isNewline)
            .lazy
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { !$0.isEmpty }
        return line.map { $0.count > 160 ? String($0.prefix(159)) + "…" : $0 }
    }

    private static func nonEmpty(_ text: String) -> String? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }
}

// MARK: - Arranging the board

/// The units of one project within a lane.
struct FleetProjectGroup: Identifiable, Sendable {
    /// The repository name; nil for units with no known folder.
    let project: String?
    let works: [FleetWork]

    var projectID: String? = nil
    var id: String { projectID ?? project ?? "" }
}

/// One entry of Your turn: a decision from tendd's queue, or a unit whose
/// agent waits on the person.
enum FleetTurnItem: Identifiable, Sendable {
    case decision(FleetDecision)
    case work(FleetWork)

    var id: String {
        switch self {
        case .decision(let decision): "decision:\(decision.id)"
        case .work(let work): work.id
        }
    }

    /// Since when it waits on the person.
    var since: Date? {
        switch self {
        case .decision(let decision): decision.since
        case .work(let work): work.since
        }
    }

    var repo: String? {
        switch self {
        case .decision(let decision): decision.project
        case .work(let work): work.project
        }
    }

    func category(approvalSessions: [String: Set<String>]) -> TurnFilter {
        switch self {
        case .decision(let decision): decision.turnCategory
        case .work(let work):
            .waiting(hasApproval: (work.agents + work.helpers).contains {
                approvalSessions[$0.host.alias]?.contains($0.agent.agentSessionID) == true
            })
        }
    }

    static func approvalSessions(queue: TendPendingQueue) -> Set<String> {
        Set(queue.items.compactMap { item -> String? in
            guard case .agentWaiting(let waiting) = item,
                  waiting.providerApprovals?.isEmpty == false else { return nil }
            return waiting.sessionID
        })
    }

    var triageHost: String {
        switch self {
        case .decision(let decision): decision.host.alias
        case .work(let work): work.focus?.host.alias ?? work.hostAliases.first ?? "local"
        }
    }

    var cardID: String {
        switch self {
        case .decision(let decision): decision.id
        case .work(let work): work.id
        }
    }

    var triageTitle: String {
        switch self {
        case .decision(let decision): decision.title
        case .work(let work): work.title
        }
    }

    var isSystemAsk: Bool {
        if case .decision(let decision) = self { return decision.isSystemAsk }
        return false
    }
}

/// Home's numbers, each with one meaning (apps/shared/Design/COUNTS.md),
/// as `FleetBoard.counts` works them out. Your turn is its units and
/// decisions without the questions nobody can answer and without FYIs,
/// and is also the rail's Home badge; In progress and Finished count their folded units
/// too; Finished leaves out what Mark reviewed set aside, which is
/// `reviewed`. Decided history is never counted.
struct FleetCounts: Equatable, Sendable {
    var yourTurn = 0
    var inProgress = 0
    var finished = 0
    /// Of `finished`, the main list: recent, not an empty session or a
    /// possible helper. Finished's header.
    var finishedShown = 0
    /// Of `finished`, idle over a day and idle over a week (tendd's
    /// `AgeGroup`). Both fold into the one Earlier row.
    var finishedOlder = 0
    var finishedStale = 0
    var reviewed = 0
    /// Declared FYIs (`collaboration_fyi_v1`): Your turn's FYI group, never
    /// in Your turn's number or a badge. tendd's `counts.fyi`.
    var fyi = 0

    /// Of `finished`, the one Earlier row: every unit idle over a day.
    /// tendd's `counts.finished_earlier`.
    var finishedEarlier: Int { finishedOlder + finishedStale }

    /// The number a lane's header shows: Finished's counts only its main
    /// list, each fold row says its own.
    func count(_ lane: FleetLane) -> Int {
        switch lane {
        case .needsYou: yourTurn
        case .running: inProgress
        case .finished: finishedShown
        }
    }
}

/// Where a Finished unit sits by the age of its last turn (tendd's
/// `AgeGroup`).
enum FleetAgeGroup: Sendable {
    case recent, older, stale
}

/// A lane header's number: what the lane shows, the unfiltered total
/// beside it while a host or project filter narrows the lane, and a mark
/// when a decision queue was not read whole, so it never reads as all.
struct FleetLaneNumber: Equatable, Sendable {
    var shown: Int
    /// Set only while a filter leaves fewer than the lane holds.
    var total: Int?
    var partial = false

    init(shown: Int, total: Int? = nil, partial: Bool = false) {
        self.shown = shown
        self.total = total.flatMap { $0 != shown ? $0 : nil }
        self.partial = partial
    }

    var text: String {
        let number = total.map { String(localized: "\(shown) of \($0)") } ?? "\(shown)"
        return partial ? number + "+" : number
    }
}

/// Your turn's entries of one project.
struct FleetTurnGroup: Identifiable, Sendable {
    let project: String?
    let items: [FleetTurnItem]
    /// tendd's own items, after every project's.
    var isSystem = false

    var projectID: String? = nil
    var id: String { isSystem ? "\u{0}system" : projectID ?? project ?? "" }
}

extension FleetBoard {
    /// How long a finished unit stays in the Finished lane's main list.
    static let recentFinish: TimeInterval = 24 * 3600
    /// Idle longer than this, a finished unit is `stale` (tendd's
    /// `AgeGroup`); in Home it folds into Earlier like any unit idle over
    /// `recentFinish`.
    static let staleFinish: TimeInterval = 7 * 24 * 3600

    /// Units grouped by project, a project placed where its first unit
    /// is, so the lane's order (the longest wait, the latest change) still
    /// decides which project comes first.
    static func byProject(_ works: [FleetWork], workProjectIDs: [String: String] = [:]) -> [FleetProjectGroup] {
        grouped(works) { workProjectIDs[$0.id] ?? $0.projectID }.map { group in
            FleetProjectGroup(project: group.items.first?.project, works: group.items, projectID: group.project)
        }
    }

    /// Your turn's entries grouped by project the same way.
    /// tendd's own items are kept out of the projects and come last in a
    /// group of their own, so grouping never pulls one ahead of an agent's.
    static func byProject(
        _ items: [FleetTurnItem], cards: [String: FleetTurnSummary.Card] = [:], workProjectIDs: [String: String] = [:]
    ) -> [FleetTurnGroup] {
        let system = items.filter(\.isSystemAsk)
        let groups = grouped(items.filter { !$0.isSystemAsk }) { item in
            if let projectID = workProjectIDs[item.cardID] ?? cards[item.cardID]?.projectID { return projectID }
            if case .work(let work) = item { return work.projectID }
            return item.repo
        }.map { group in
            let first = group.items.first
            let label = first.flatMap { cards[$0.cardID]?.project ?? $0.repo }
            return FleetTurnGroup(project: label, items: group.items, projectID: group.project)
        }
        return system.isEmpty ? groups : groups + [FleetTurnGroup(project: nil, items: system, isSystem: true)]
    }

    private static func grouped<Item>(_ items: [Item], by repo: (Item) -> String?) -> [(project: String?, items: [Item])] {
        var order: [String?] = []
        var groups: [String: [Item]] = [:]
        for item in items {
            let project = repo(item)
            let key = project ?? ""
            if groups[key] == nil { order.append(project) }
            groups[key, default: []].append(item)
        }
        return order.map { ($0, groups[$0 ?? ""] ?? []) }
    }

    /// Your turn as one list: the daemon's decisions and the units whose
    /// agents wait, longest wait first, whichever kind each is. tendd's own
    /// items (peer recovery and the like) stay after everything an agent
    /// asked. An unknown time counts as the longest wait; on a tie a
    /// decision comes first, then the order each list came in.
    static func yourTurn(works: [FleetWork], decisions: [FleetDecision]) -> [FleetTurnItem] {
        let items = decisions.map(FleetTurnItem.decision) + works.map(FleetTurnItem.work)
        return items.enumerated().sorted { lhs, rhs in
            let (left, right) = (lhs.element, rhs.element)
            if left.isSystemAsk != right.isSystemAsk { return !left.isSystemAsk }
            let leftSince = left.since ?? .distantPast
            let rightSince = right.since ?? .distantPast
            if leftSince != rightSince { return leftSince < rightSince }
            return lhs.offset < rhs.offset
        }.map(\.element)
    }

    /// A finished unit whose last turn is within `recentFinish`, or one
    /// with no known time.
    static func isRecent(_ work: FleetWork, now: Date = .now) -> Bool {
        ageGroup(work, now: now) == .recent
    }

    /// By the unit's last turn, else (no turn known) its last change.
    static func ageGroup(_ work: FleetWork, now: Date = .now) -> FleetAgeGroup {
        guard let turn = work.finishedTime else { return .recent }
        let age = now.timeIntervalSince(turn)
        if age > staleFinish { return .stale }
        if age > recentFinish { return .older }
        return .recent
    }

    /// Home's numbers (apps/shared/Design/COUNTS.md), the ones the lane
    /// headers and the rail's badge show, from the units and decisions
    /// given: the whole board for the totals, the filtered one for what a
    /// filter leaves.
    static func counts(works: [FleetWork], decisions: [FleetDecision], marks: FleetReviewMarks, now: Date = .now) -> FleetCounts {
        var counts = FleetCounts()
        // Your turn is decisions only: an FYI is not the person's turn.
        counts.yourTurn = decisions.lazy.filter(\.isYourTurn).count
        counts.fyi = decisions.lazy.filter(\.isFYI).count
        for work in works {
            switch work.lane {
            case .needsYou: counts.yourTurn += 1
            case .running: counts.inProgress += 1
            case .finished:
                if marks.hides(work) {
                    counts.reviewed += 1
                    continue
                }
                counts.finished += 1
                // Each in exactly one row, folded in the lane's order.
                guard !work.isProbableHelper, !work.isEmptySession else { continue }
                switch ageGroup(work, now: now) {
                case .recent: counts.finishedShown += 1
                case .older: counts.finishedOlder += 1
                case .stale: counts.finishedStale += 1
                }
            }
        }
        return counts
    }

    /// The units on the chosen host and in the chosen project.
    static func filter(_ works: [FleetWork], host: String?, project: String?) -> [FleetWork] {
        works.filter { work in
            (host == nil || work.hostAliases.contains(host!))
                && (project == nil || work.project == project)
        }
    }
}

// MARK: - Acting on a unit

/// What the person can type to a unit's agent from the inspector.
enum FleetReply: Equatable, Sendable {
    /// The agent asked a question and waits for the answer.
    case answer
    /// The unit finished; a new instruction sends it back to work.
    case sendBack
}

/// The agent and the exact question a reply is written for. A draft keeps
/// its target, so text written for one question never goes to another
/// agent, a replacement session, or the same agent's next question.
struct FleetReplyTarget: Equatable, Sendable {
    let kind: FleetReply
    let agentID: String
    let sessionID: String
    let state: String
    let stateEnteredAt: String?
    let owner: String

    init(kind: FleetReply, agent hosted: TendHostedAgent) {
        self.kind = kind
        agentID = hosted.id
        sessionID = hosted.agent.agentSessionID
        state = hosted.agent.state
        stateEnteredAt = hosted.agent.stateEnteredAt
        owner = FleetBoard.owner(hosted)
    }

    /// The agent at the pane is still the one, at the same question.
    func matches(_ agent: TendAgent?) -> Bool {
        guard let agent else { return false }
        return agent.agentSessionID == sessionID && agent.state == state && agent.stateEnteredAt == stateEnteredAt
    }
}

extension FleetBoard {
    static func replyTarget(for work: FleetWork) -> FleetReplyTarget? {
        guard let kind = reply(for: work), let focus = work.focus else { return nil }
        return FleetReplyTarget(kind: kind, agent: focus)
    }

    /// Text goes only to an agent at its prompt: one asking a question, or
    /// one done with its turn. A choice dialog, an error, or a working agent
    /// is handled in the pane, where the person sees what they answer.
    static func reply(for work: FleetWork) -> FleetReply? {
        guard let focus = work.focus, focus.pane != nil else { return nil }
        if work.lane == .needsYou, case .asked = focus.agent.status { return .answer }
        switch (work.lane, focus.agent.state) {
        case (.needsYou, "waiting_input"): return .answer
        case (.finished, "idle"), (.finished, "done"): return .sendBack
        default: return nil
        }
    }

    /// The empty state only when nothing is hidden either, so a board of
    /// reviewed units keeps the lanes and their Show reviewed control.
    static func showsEmptyBoard(visible: Int, reviewed: Int) -> Bool {
        visible == 0 && reviewed == 0
    }

    /// The agent waits on a choice only its pane can show.
    static func choosesInPane(_ work: FleetWork) -> Bool {
        work.lane == .needsYou && work.focus?.agent.state == "waiting_choice"
    }
}

/// Text for one unit's agent, the question it answers, and the send in
/// flight for it. Owned by the board, not by an inspector, so closing and
/// reopening the inspector never forgets a pending send or allows a
/// second one.
struct FleetReplyDraft: Equatable, Sendable {
    struct Submission: Equatable, Sendable {
        let id: UUID
        let text: String
        let target: FleetReplyTarget
        let version: Int
    }

    private(set) var text = ""
    private(set) var target: FleetReplyTarget?
    /// Bumped by every edit, so a finished send clears only what it sent.
    private(set) var version = 0
    private(set) var pending: Submission?
    private(set) var failure: String?
    private(set) var sent = false

    var isSending: Bool { pending != nil }
    var hasText: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    /// Nothing to keep: no text, no send, no result to show.
    var isIdle: Bool { !hasText && pending == nil && failure == nil && !sent }

    /// The draft belongs to the question on screen when typing starts.
    mutating func edit(_ newText: String, current: FleetReplyTarget?) {
        guard pending == nil else { return }
        text = newText
        if !hasText { target = nil } else if target == nil { target = current }
        version += 1
        sent = false
    }

    mutating func retarget(_ newTarget: FleetReplyTarget) {
        guard pending == nil else { return }
        target = newTarget
        failure = nil
        version += 1
    }

    mutating func discard() {
        guard pending == nil else { return }
        self = FleetReplyDraft(version: version + 1)
    }

    private init(version: Int) { self.version = version }
    init() {}

    /// Starts a send unless one is already in flight.
    mutating func begin() -> Submission? {
        guard pending == nil, hasText, let target else { return nil }
        let submission = Submission(
            id: UUID(),
            text: text.trimmingCharacters(in: .whitespacesAndNewlines),
            target: target,
            version: version
        )
        pending = submission
        failure = nil
        sent = false
        return submission
    }

    /// Ends the send `submission` started; a stale completion is ignored.
    mutating func finish(_ submission: Submission, error: String?) {
        guard pending?.id == submission.id else { return }
        pending = nil
        if let error {
            failure = error
            return
        }
        sent = true
        if version == submission.version && target == submission.target {
            text = ""
            target = nil
            version += 1
        }
    }
}

/// Finished units the person reviewed and set aside. A mark holds the
/// unit's revision, so the unit returns as soon as any of its agents or its
/// pipeline moves on.
struct FleetReviewMarks: Equatable, Sendable {
    static let defaultsKey = "fleetHome.reviewed"

    private(set) var marks: [String: String] = [:]
    /// The results tendd recorded as Mark reviewed from Home (their review
    /// keys). When set, it decides what is hidden and the local marks are
    /// only what is left to migrate.
    var recorded: Set<String>?

    init(marks: [String: String] = [:]) { self.marks = marks }

    init(defaults: UserDefaults) {
        marks = defaults.dictionary(forKey: Self.defaultsKey) as? [String: String] ?? [:]
    }

    func save(to defaults: UserDefaults) {
        defaults.set(marks, forKey: Self.defaultsKey)
    }

    func hides(_ work: FleetWork) -> Bool {
        guard work.lane == .finished else { return false }
        if let recorded { return recorded.contains(FleetBoard.reviewKey(work)) }
        return marks[work.id] == work.revision
    }

    /// Set once this Mac's marks have been recorded by tendd.
    static let migratedKey = "fleetHome.reviewed.migrated"

    /// Forgets every local mark, after tendd recorded them.
    mutating func clear() { marks = [:] }

    mutating func markReviewed(_ work: FleetWork) {
        marks[work.id] = work.revision
    }

    /// Drops marks for units no longer on the board.
    mutating func prune(keeping ids: Set<String>) {
        marks = marks.filter { ids.contains($0.key) }
    }
}

private extension TendAgent {
    func status(at now: Date) -> TendAgentStatus { TendAgentStatus(agent: self, now: now) }
}
