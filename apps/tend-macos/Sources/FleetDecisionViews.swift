// Home's decisions: the daemon's queue drawn as cards in Your turn and the
// review sheet. A card says what to decide, offers the asker's options and
// recommendation, links the evidence, and records the answer with tendd
// (a human-request reply, or a review disposition).
import AppKit
import Combine
import SwiftUI

// MARK: - Feed

/// Units that began to wait since tendd was last asked how it files what
/// waits (`home_turn`). The units come with each event and that answer every
/// few seconds, so without this a unit that just asked was on no list: Home
/// showed the task's older panel, or that nothing was there, until the next
/// read.
struct FleetTurnArrivals: Equatable, Sendable {
    /// tendd answers several readers from one board for up to two seconds
    /// (`BOARD_REUSE`): an answer asked for sooner than this after the unit
    /// began to wait may not know it yet.
    static let settle: TimeInterval = 3

    /// When each unit not yet filed began to wait.
    private(set) var since: [String: Date] = [:]
    private var waiting: Set<String> = []
    /// What waits in the first units read did not begin to wait now.
    private var hasUnits = false

    mutating func note(waiting now: Set<String>, at date: Date) {
        if hasUnits {
            for id in now.subtracting(waiting) { since[id] = date }
        }
        hasUnits = true
        waiting = now
        since = since.filter { now.contains($0.key) }
    }

    /// tendd answered with a place for the units in `known`.
    mutating func answered(asked: Date, known: Set<String>) {
        since = since.filter { !known.contains($0.key) && asked < $0.value.addingTimeInterval(Self.settle) }
    }
}

/// Reads this Mac's decision queue, or the review list from a daemon
/// without it, and records what the person decides. Other hosts' human
/// requests come from the console mailbox the app already reads; their open
/// review items from their Fleet queues, decided on the dashboard.
@MainActor
final class FleetDecisionFeed: ObservableObject {
    @Published private(set) var turn: FleetTurnSummary?
    @Published private var arrivals = FleetTurnArrivals()
    /// Reads of the turn overlap (the schedule's, and one after each action):
    /// an answer to an earlier one never replaces a later one's.
    private var turnReads = (asked: 0, shown: 0)
    @Published private(set) var laterProblem: String?

    func loadTurn(_ client: TendIPCClient) async {
        let asked = Date()
        let read = beginTurnRead()
        let summary = try? await client.homeTurn()
        ingestTurn(summary, asked: asked, read: read)
    }

    func beginTurnRead() -> Int {
        turnReads.asked += 1
        return turnReads.asked
    }

    /// The answer to the `homeTurn` begun as `read` at `asked`; nil when it
    /// failed.
    func ingestTurn(_ summary: FleetTurnSummary?, asked: Date, read: Int) {
        guard read > turnReads.shown else { return }
        turnReads.shown = read
        if turn != summary { turn = summary }
        guard let summary else { return }
        var next = arrivals
        next.answered(asked: asked, known: Set(summary.cards.keys))
        if next != arrivals { arrivals = next }
    }

    /// The units on the board changed, maybe before tendd was asked again
    /// how it files the ones that wait.
    func noteUnits(_ works: [FleetWork], at now: Date = .now) {
        var next = arrivals
        next.note(waiting: Set(works.lazy.filter { $0.lane == .needsYou }.map(\.id)), at: now)
        if next != arrivals { arrivals = next }
    }

    /// This unit began to wait after the turn on screen was read, which
    /// therefore cannot say where it goes. One tendd has filed elsewhere
    /// (put off, needs an account) is never unread.
    func isUnread(_ unitID: String) -> Bool {
        guard let turn else { return false }
        return turn.cards[unitID] == nil && arrivals.since[unitID] != nil
    }

    /// Whether a unit that waits belongs in Your turn: tendd says so, or it
    /// has not been asked since. `decisions` are the ones Your turn shows:
    /// a wait that the agent's own question is about is that question, not a
    /// second item.
    func showsInYourTurn(_ work: FleetWork, decisions: [FleetDecision]) -> Bool {
        guard let turn else { return true }
        if let card = turn.cards[work.id] { return card.lane == "needs_you" }
        guard isUnread(work.id) else { return false }
        guard let focus = work.focus, focus.agent.awaitingReply != nil else { return true }
        return !decisions.contains {
            guard case .humanRequest = $0.source, !$0.isSystemAsk else { return false }
            return $0.askerAgentID == focus.id
        }
    }

    /// The units that wait and tendd's count does not have yet.
    func unreadCount(_ works: [FleetWork], decisions: [FleetDecision]) -> Int {
        works.count { $0.lane == .needsYou && isUnread($0.id) && showsInYourTurn($0, decisions: decisions) }
    }

    func later(_ client: TendIPCClient, id: String, choice: String?) async {
        guard let revision = turn?.cards[id]?.revision else { return }
        do {
            try await client.setLater(id: id, revision: revision, choice: choice)
            laterProblem = nil
        } catch {
            laterProblem = error.localizedDescription
        }
        await loadTurn(client)
    }

    @Published private(set) var queue: TendPendingQueue? { didSet { sourceRevision &+= 1 } }
    @Published private(set) var reviews: [TendReviewItem] = [] { didSet { sourceRevision &+= 1 } }
    /// Other Fleet hosts' queues, for their review items; read on the
    /// board's schedule (`FleetDecisionSchedule`), kept between reads.
    @Published private(set) var remoteQueues: [(host: TendFleetHostIdentity, queue: TendPendingQueue)] = [] {
        didSet { sourceRevision &+= 1 }
    }
    /// The dashboard tendd named, where another host's review is decided.
    @Published private(set) var dashboard: URL?
    /// The hosts in `remoteQueues` whose review items are decided on the
    /// dashboard; the others' are listed and counted, not acted on.
    @Published private(set) var reviewHosts: Set<String> = [] {
        didSet { sourceRevision &+= 1 }
    }
    /// Bumped with every change of `queue`, `reviews` or `remoteQueues`.
    private var sourceRevision: UInt64 = 0
    /// The last merged decisions and what they were built from: Home asks
    /// on every redraw, and they change only when one of these does.
    private var cachedDecisions: (key: DecisionsKey, value: [FleetDecision])?
    /// How many times the decisions were merged, for tests.
    private(set) var decisionBuilds = 0

    private struct DecisionsKey: Equatable {
        let source: UInt64
        let messages: UInt64
        let agents: UInt64
        let localHost: TendFleetHostIdentity
    }
    @Published private(set) var problem: String?
    /// This Mac's queue was not read whole at the last read: a source
    /// tendd could not read, a cut page that may have left folded
    /// questions out, or a failed read. Unlike `problem`, never about
    /// anything but the decisions (COUNTS.md `coverage`).
    @Published private(set) var localPartial = false
    /// Other Fleet hosts whose queue the last read did not read whole: it
    /// failed, came back cut or with a source missing, or the host sends
    /// none (offline, or an older tendd).
    @Published private(set) var partialHosts: Set<String> = []
    /// When the other hosts' queues were last applied, so another reader
    /// can use them instead of reading them again.
    private(set) var lastRemoteRead: Date?
    private var remoteLoading = false
    private var remoteStarted: UInt64 = 0
    private var remoteApplied: UInt64 = 0
    private var localStarted: UInt64 = 0
    private var localApplied: UInt64 = 0
    /// A read of this Mac's queue was asked for during one.
    private var localReloadRequested = false
    /// Questions this app answered or declined, by decision id: hidden
    /// until both the host's queue and its mailbox were read whole after
    /// the write (`FleetWrittenQuestion`), so neither a queue nor a mailbox
    /// copy read before the answer can bring one back.
    private(set) var written: [String: FleetWrittenQuestion] = [:] {
        didSet { sourceRevision &+= 1 }
    }
    /// Decisions being recorded, by id.
    @Published private(set) var busy: Set<String> = []
    /// What the daemon lets Can't be answered do: Keep (`subject_check_v1`)
    /// and Close all (`close_unanswerable_v1`, only while its switch is on).
    @Published private(set) var canKeep = false
    @Published private(set) var canCloseAll = false
    /// What the last Close all closed and skipped, in words.
    @Published var closeAllResult: (ok: Bool, text: String)?
    /// The last error recording a decision, by id.
    @Published var failures: [String: String] = [:]
    /// The open answer and the text typed so far, per card: a keystroke
    /// redraws its card, not every view that watches the feed.
    let drafts = FleetDecisionDrafts()
    /// Past decisions on this Mac's daemon, for the history view.
    @Published private(set) var history: TendDecisionHistory?
    /// Why the last history read failed; the view offers a retry.
    @Published private(set) var historyError: String?
    /// The daemon has no `decision_history` (an older tendd).
    @Published private(set) var historyUnsupported = false
    @Published private(set) var historyLoading = false
    /// Results marked Mark reviewed in Home that tendd holds a record of; nil
    /// while the daemon cannot record or report them, when Home keeps its
    /// own marks instead.
    @Published private(set) var reviewedKeys: Set<String>?
    /// Mark reviewed sent and not yet seen in the history.
    var pendingKeys: Set<String> = []
    var lastHistoryLoad = Date.distantPast
    var lastReviewedLoad = Date.distantPast
    /// Bumped by every read of the review records and every record, so a
    /// read that started earlier never overwrites a later answer.
    var reviewedGeneration = 0
    /// Where an unfinished read of the review records stopped, and what it
    /// found so far.
    private var scan: (offset: Int, keys: Set<String>)?
    static let historyEvery: TimeInterval = 30
    private var loading = false

    private var perfSubscription: AnyCancellable?

    init() {
        perfSubscription = TendPerf.observe(self, "decision.publish")
    }

    /// Reads the decision queue of every Fleet host that sends one
    /// (`FleetDecisions.readsQueue`), all at once, and the dashboard to act
    /// on them on: their questions nobody can answer fold here, and their
    /// open review items are listed, decided on the dashboard where
    /// `FleetDecisions.decidesReviews` holds. One read at a time: a call
    /// during one is dropped (the board's schedule reads again after it).
    func loadRemote(_ client: TendIPCClient, hosts: [TendFleetHost]) async {
        guard !remoteLoading else { return }
        remoteLoading = true
        defer { remoteLoading = false }
        let generation = beginRemote()
        let link = await client.dashboardURL
        if dashboard != link { dashboard = link }
        let read = hosts.filter(FleetDecisions.readsQueue).map(\.identity)
        let found = await Self.readRemote(client, hosts: read)
        apply(hosts: hosts, read: read, found: found, generation: generation)
    }

    /// Each host's queue by its position in `hosts`; a host that cannot be
    /// read now has none.
    nonisolated static func readRemote(_ client: TendIPCClient, hosts: [TendFleetHostIdentity]) async -> [Int: TendPendingQueue] {
        await withTaskGroup(of: (Int, TendPendingQueue?).self) { group in
            for (index, host) in hosts.enumerated() {
                group.addTask { (index, try? await client.remoteDecisionQueue(host: host)) }
            }
            var found: [Int: TendPendingQueue] = [:]
            for await (index, queue) in group {
                if let queue { found[index] = queue }
            }
            return found
        }
    }

    /// A number for a read of the other hosts' queues about to start: a
    /// read that started earlier than one already applied is stale.
    func beginRemote() -> UInt64 {
        remoteStarted &+= 1
        return remoteStarted
    }

    /// What one read of the other hosts' queues found: `read` are the
    /// Fleet `hosts` that send one, `found` each one's queue by its
    /// position there, `generation` from `beginRemote` when it started.
    /// From the feed's own read or the model's read of the same queues
    /// (`AppModel.refreshFoldedQuestions`). False, and nothing changed,
    /// when a read that started later was applied first.
    @discardableResult
    func apply(hosts: [TendFleetHost], read: [TendFleetHostIdentity], found: [Int: TendPendingQueue], generation: UInt64) -> Bool {
        guard generation > remoteApplied else { return false }
        remoteApplied = generation
        // A host read after the write says where its questions stand; a
        // failed read says nothing. A host no queue was asked of has none
        // that could list them.
        let answered = Set(read.enumerated().compactMap { index, host in found[index] == nil ? nil : host.alias })
        let asked = Set(read.map(\.alias))
        updateWritten { write in
            guard !write.local, write.queueAfter < generation else { return }
            if answered.contains(write.host) || !asked.contains(write.host) { write.queueRead = true }
        }
        lastRemoteRead = Date()
        let deciding = Set(hosts.filter(FleetDecisions.decidesReviews).map(\.alias))
        if reviewHosts != deciding { reviewHosts = deciding }
        let queues = read.enumerated().compactMap { index, host in
            found[index].map { (host: host, queue: $0) }
        }
        // Every other Fleet host whose queue was not read whole: offline,
        // without one to send, a failed read, or a cut or partial page.
        let complete = Set(read.enumerated().compactMap { index, host in
            found[index]?.isComplete == true ? host.alias : nil
        })
        let partial = Set(hosts.filter { !$0.local && !complete.contains($0.alias) }.map(\.alias))
        if partialHosts != partial { partialHosts = partial }
        // Polled every few seconds while Home is open: an unchanged read
        // publishes nothing, so it neither redraws Home nor rebuilds the
        // merged decisions.
        if !Self.sameQueues(queues, remoteQueues) { remoteQueues = queues }
        return true
    }

    /// Whether Your turn's number may leave decisions out: a queue on
    /// `host` (every host when nil) was not read whole.
    func isPartial(host: String?, localHost: String) -> Bool {
        guard let host else { return localPartial || !partialHosts.isEmpty }
        return host == localHost ? localPartial : partialHosts.contains(host)
    }

    /// Whether two reads of the other hosts' queues hold the same hosts and
    /// queues in the same order. Tuples are not `Equatable`.
    static func sameQueues(
        _ lhs: [(host: TendFleetHostIdentity, queue: TendPendingQueue)],
        _ rhs: [(host: TendFleetHostIdentity, queue: TendPendingQueue)]
    ) -> Bool {
        lhs.count == rhs.count && zip(lhs, rhs).allSatisfy { $0.host == $1.host && $0.queue == $1.queue }
    }

    /// Reads this Mac's queue. A call during a read is not dropped: one
    /// more read follows it, so an answer recorded meanwhile shows.
    func load(_ client: TendIPCClient, works: [FleetWork] = []) async {
        guard !loading else {
            localReloadRequested = true
            return
        }
        loading = true
        defer { loading = false }
        repeat {
            localReloadRequested = false
            await readLocal(client)
        } while localReloadRequested
        // Without the board there is nothing to decide what to hide for.
        if !works.isEmpty { await loadReviewed(client, works: works, force: false) }
    }

    private func readLocal(_ client: TendIPCClient) async {
        TendPerf.count("decision.poll")
        let generation = beginLocal()
        do {
            // Polled every few seconds while Home is open: assign only what
            // changed, so an unchanged queue does not redraw the board.
            if let queue = try await client.decisionQueue(limit: FleetDecisions.displayQueueLimit) {
                await ingestLocal(queue, client: client, generation: generation)
            } else {
                let page = try await client.reviewItems(offset: 0, limit: 200)
                guard claimLocal(generation, read: true) else { return }
                if queue != nil { queue = nil }
                if reviews != page.items { reviews = page.items }
                setProblem(nil)
                setLocalPartial(page.hasMore)
            }
        } catch {
            guard claimLocal(generation, read: false) else { return }
            setProblem(String(localized: "Could not read decisions: \(error.localizedDescription)"))
            setLocalPartial(true)
        }
    }

    /// A number for a read of this Mac's queue about to start.
    func beginLocal() -> UInt64 {
        localStarted &+= 1
        return localStarted
    }

    /// Whether a read of this Mac's queue that started at `generation` is
    /// the latest; `read` is whether it read the queue (a failure does
    /// not count as having seen where this Mac's answers stand).
    private func claimLocal(_ generation: UInt64, read: Bool) -> Bool {
        guard generation > localApplied else { return false }
        localApplied = generation
        if read {
            updateWritten { write in
                if write.local, write.queueAfter < generation { write.queueRead = true }
            }
        }
        return true
    }

    /// Hides a question this app just answered or declined until a queue
    /// read and a mailbox read of its host, both started after the write
    /// (`mailboxAfter` is `AppModel.inboxReadsStarted` then), went through.
    func noteWritten(_ decision: FleetDecision, mailboxAfter: UInt64) {
        written[decision.id] = FleetWrittenQuestion(
            host: decision.host.alias, local: decision.host.local,
            queueAfter: decision.host.local ? localStarted : remoteStarted,
            mailboxAfter: mailboxAfter
        )
    }

    /// A mailbox read that started at `generation` went through for
    /// `hosts`; `messages` is the mailbox now. A question it holds as
    /// settled needs no more reads.
    func noteMailboxRead(hosts: Set<String>, generation: UInt64, messages: [TendOperatorMessage]) {
        guard !written.isEmpty else { return }
        let settled = FleetDecisions.settledQuestions(messages)
        var next = written
        for (id, write) in written where settled.contains(id)
            || (hosts.contains(write.host) && write.mailboxAfter < generation) {
            next[id]?.mailboxRead = true
        }
        next = next.filter { !$0.value.isReadBack }
        if next != written { written = next }
    }

    /// Changes every marker, then drops the ones read back on both sides,
    /// in one assignment.
    private func updateWritten(_ change: (inout FleetWrittenQuestion) -> Void) {
        guard !written.isEmpty else { return }
        var next = written
        for key in next.keys { change(&next[key]!) }
        next = next.filter { !$0.value.isReadBack }
        if next != written { written = next }
    }

    /// What no queue read may list again: the mailbox's settled questions
    /// and this app's own answers not yet read back.
    func settled(messages: [TendOperatorMessage]) -> Set<String> {
        FleetDecisions.settledQuestions(messages).union(written.keys)
    }

    /// This Mac's queue as one read found it (the feed's, or the model's
    /// read for the folded questions), unless a later read was applied.
    func ingestLocal(_ read: TendPendingQueue, client: TendIPCClient, generation: UInt64) async {
        let queue = read.projected(limit: FleetDecisions.displayQueueLimit)
        let keep = await client.supports(tendSubjectCheckCapability)
        let close = await client.supports(tendCloseUnanswerableCapability)
        guard claimLocal(generation, read: true) else { return }
        if self.queue != queue { self.queue = queue }
        if canKeep != keep { canKeep = keep }
        if canCloseAll != close { canCloseAll = close }
        if !reviews.isEmpty { reviews = [] }
        if !queue.unavailable.isEmpty {
            setProblem(String(localized: "Some decisions could not be read: \(queue.unavailable.joined(separator: "; "))"))
        } else if FleetDecisions.omitsFoldedRows(queue) {
            // The mailbox cannot fill in what the cut page left out.
            setProblem(String(localized: "Showing the first decisions on this Mac; more are waiting."))
        } else {
            setProblem(nil)
        }
        // A cut page or an entry this app could not read leaves decisions
        // out even when the mailbox fills some in.
        setLocalPartial(!queue.isComplete)
    }

    private func setProblem(_ problem: String?) {
        if self.problem != problem { self.problem = problem }
    }

    private func setLocalPartial(_ partial: Bool) {
        if localPartial != partial { localPartial = partial }
    }

    /// Reads the history (for the history view) at most every
    /// `historyEvery` seconds, or now.
    func loadHistory(_ client: TendIPCClient, force: Bool) async {
        guard await client.supports(tendDecisionQueueCapability) else {
            if history != nil { history = nil }
            if !historyUnsupported { historyUnsupported = true }
            if historyError != nil { historyError = nil }
            return
        }
        if historyUnsupported { historyUnsupported = false }
        guard force || Date().timeIntervalSince(lastHistoryLoad) >= Self.historyEvery else { return }
        lastHistoryLoad = Date()
        historyLoading = true
        defer { historyLoading = false }
        do {
            guard let history = try await client.decisionHistory() else { return }
            if self.history != history { self.history = history }
            if historyError != nil { historyError = nil }
        } catch {
            // The last good history stays on screen under the error.
            historyError = String(localized: "Could not read the decision history: \(error.localizedDescription)")
        }
    }

    /// Which of the board's finished results tendd recorded as Mark reviewed.
    /// Reads every review item newest first, page by page, back to the
    /// oldest finished result on the board (a review of it cannot be older
    /// than its finish), so nothing that still matters falls out of a
    /// window. An overlapping older read never replaces a newer one.
    func loadReviewed(_ client: TendIPCClient, works: [FleetWork], force: Bool) async {
        guard await client.supports("review_record_v1"), await client.supports("review_items_v1") else {
            if reviewedKeys != nil { reviewedKeys = nil }
            return
        }
        guard force || Date().timeIntervalSince(lastReviewedLoad) >= Self.historyEvery else { return }
        lastReviewedLoad = Date()
        reviewedGeneration += 1
        let generation = reviewedGeneration
        let cutoff = FleetDecisionRecord.cutoff(for: works)
        // A scan that ran out of pages last time goes on where it stopped:
        // newer records only push older ones further down, so nothing is
        // skipped, at worst read twice.
        var recorded = scan?.keys ?? []
        var offset = scan?.offset ?? 0
        var complete = false
        do {
            for _ in 0..<FleetDecisionRecord.maxReviewPages {
                let page = try await client.reviewPage(offset: offset, limit: FleetDecisionRecord.reviewPageSize)
                recorded.formUnion(FleetDecisionRecord.reviewedKeys(in: page.items))
                offset += page.items.count
                let oldest = page.items.last?.requestedAt.flatMap(TendUsageTimestamp.parse)
                if !page.hasMore || page.items.isEmpty { complete = true; break }
                if let cutoff, let oldest, oldest < cutoff { complete = true; break }
            }
        } catch {
            TendLog.app.warning("reading review records failed: \(error.localizedDescription, privacy: .public)")
            return
        }
        guard generation == reviewedGeneration else { return }
        pendingKeys.subtract(recorded)
        let keys: Set<String>
        if complete {
            scan = nil
            keys = recorded.union(pendingKeys)
        } else {
            // Unread records may still hold a review: what is known stays
            // hidden, and nothing is unhidden until the scan completes.
            scan = (offset, recorded)
            // Go on at the next refresh (seconds away), not in 30 s.
            lastReviewedLoad = .distantPast
            keys = recorded.union(pendingKeys).union(reviewedKeys ?? [])
        }
        if reviewedKeys != keys { reviewedKeys = keys }
    }

    /// Whether the last read of the review records reached every one that
    /// could matter.
    var reviewedIsComplete: Bool { scan == nil }

    /// Mark reviewed, recorded by tendd. Hidden at once; shown again with the
    /// reason if the record fails.
    func recordLooksGood(_ work: FleetWork, client: TendIPCClient, works: [FleetWork]) async {
        guard let target = FleetBoard.reviewTarget(work) else { return }
        let key = FleetBoard.reviewKey(work)
        pendingKeys.insert(key)
        reviewedKeys?.insert(key)
        // A read already under way predates this record.
        reviewedGeneration += 1
        do {
            let recorded = try await client.recordDecision(
                target: target, key: key, summary: FleetDecisionRecord.summary(work), disposition: .accepted, note: nil
            )
            if !recorded { throw TendIPCError.server(String(localized: "tendd cannot record reviews; update tend and restart tendd")) }
        } catch {
            pendingKeys.remove(key)
            reviewedKeys?.remove(key)
            problem = String(localized: "Could not mark as reviewed: \(error.localizedDescription)")
        }
        await loadReviewed(client, works: works, force: true)
    }

    /// Records the results the person marked reviewed in this Mac's
    /// settings before tendd kept the record, once. Only marks that still
    /// hide a unit on the board mean anything; the rest are dropped. True
    /// only when every mark that mattered was recorded.
    func migrate(_ marks: FleetReviewMarks, works: [FleetWork], client: TendIPCClient) async -> Bool {
        var succeeded = true
        for work in works where marks.marks[work.id] == work.revision && work.lane == .finished {
            guard let target = FleetBoard.reviewTarget(work) else { continue }
            do {
                let recorded = try await client.recordDecision(
                    target: target, key: FleetBoard.reviewKey(work), summary: FleetDecisionRecord.summary(work),
                    disposition: .accepted, note: nil
                )
                // The daemon stopped recording (a reconnect to an older one):
                // keep the marks for the next try.
                if !recorded { succeeded = false }
            } catch {
                succeeded = false
                TendLog.app.warning("moving a review mark to tendd failed: \(error.localizedDescription, privacy: .public)")
            }
        }
        await loadReviewed(client, works: works, force: true)
        return succeeded
    }

    /// What Home shows, oldest-blocked first, each with the asking agent's
    /// checkout when Home knows it.
    func decisions(_ model: AppModel) -> [FleetDecision] {
        guard let local = model.fleetHosts.first(where: \.local)?.identity else { return [] }
        let key = DecisionsKey(
            source: sourceRevision, messages: model.operatorMessagesRevision,
            agents: model.askersRevision, localHost: local
        )
        if let cachedDecisions, cachedDecisions.key == key { return cachedDecisions.value }
        decisionBuilds += 1
        TendPerf.count("decision.merge")
        let merged = FleetDecisions.withRemote(
            FleetDecisions.merge(queue: queue, reviews: reviews, messages: model.operatorMessages, localHost: local),
            queues: remoteQueues,
            deciding: reviewHosts,
            settled: settled(messages: model.operatorMessages)
        )
        .filter { written[$0.id] == nil }
        let value = FleetDecisions.attachAskers(merged, index: model.hostedAgentIndex)
        cachedDecisions = (key, value)
        drafts.prune(keeping: Set(value.map(\.id)))
        return value
    }

    /// The open answer for `id`: one composer at a time across Home and the
    /// Review sheet, so a keyboard Send can only reach the one on screen.
    func draft(for id: String) -> Binding<String?> {
        drafts.binding(for: id)
    }

    /// Replies to a human request as the person; tendd records the answer.
    func answer(_ decision: FleetDecision, text: String, model: AppModel) async -> Bool {
        guard case .humanRequest(let requestID) = decision.source, writable(decision) else { return false }
        guard let route = model.consoleRoute(hostAlias: decision.host.alias) else {
            failures[decision.id] = String(localized: "\(decision.host.alias) is not connected.")
            return false
        }
        return await record(decision, model: model) {
            try await model.client.replyCollaboration(
                host: route.host, pane: route.pane, requestID: requestID, status: "completed", body: text
            )
            self.settle(decision, model: model)
            await model.refreshOperatorInbox(force: false, hostAliases: [decision.host.alias])
        }
    }

    /// A question on a host that only lets this Mac look is answered there.
    private func writable(_ decision: FleetDecision) -> Bool {
        guard decision.observeOnly else { return true }
        failures[decision.id] = String(localized: "Decide this on \(decision.host.alias).")
        return false
    }

    /// The write went through: the card leaves at once, and the queue that
    /// listed it is read again.
    func settle(_ decision: FleetDecision, model: AppModel) {
        noteWritten(decision, mailboxAfter: model.inboxReadsStarted)
        model.homeBoard.requestDecisions(decision.host.local ? [.local] : [.remote])
    }

    /// Declines a human request without an answer: the asker, if it is
    /// still there, reads the person's reason, or that they declined it
    /// when they gave none; tendd's own items record it as their decision.
    /// Either way it leaves every client's queue, on the host that holds it.
    func decline(_ decision: FleetDecision, reason: String, model: AppModel) async -> Bool {
        guard case .humanRequest(let requestID) = decision.source, writable(decision) else { return false }
        guard let route = model.consoleRoute(hostAlias: decision.host.alias) else {
            failures[decision.id] = String(localized: "\(decision.host.alias) is not connected.")
            return false
        }
        return await record(decision, model: model) {
            try await model.client.replyCollaboration(
                host: route.host, pane: route.pane, requestID: requestID, status: "declined",
                body: FleetDecisions.declineBody(reason)
            )
            self.settle(decision, model: model)
            await model.refreshOperatorInbox(force: false, hostAliases: [decision.host.alias])
        }
    }

    /// How many questions nobody can answer, exact even when the queue
    /// was cut (0 from a daemon that does not fold them).
    var unanswerableCount: Int { queue?.unanswerableCount ?? 0 }

    /// The exact counts by host: this Mac's (`localHost`) and every other
    /// host's queue read over Fleet.
    func unanswerableCounts(localHost: String) -> [String: Int] {
        var counts = [localHost: unanswerableCount]
        for entry in remoteQueues where !entry.host.local {
            counts[entry.host.alias] = entry.queue.unanswerableCount
        }
        return counts
    }

    /// Keep: puts a question nobody can answer back in Your turn until its
    /// asker is seen again and gone again.
    func keep(_ decision: FleetDecision, model: AppModel) async -> Bool {
        guard case .humanRequest(let requestID) = decision.source, let unanswerable = decision.unanswerable else { return false }
        let succeeded = await record(decision, model: model) {
            try await model.client.decisionKeep(requestID: requestID, episode: unanswerable.episode)
        }
        await model.refreshFoldedQuestions(force: true)
        return succeeded
    }

    /// Close all: declines exactly `decisions` as listed, after the
    /// person's one confirmation; what tendd skipped is said.
    func closeAll(_ decisions: [FleetDecision], model: AppModel) async {
        let pairs: [(requestID: String, episode: String)] = decisions.compactMap { decision in
            guard case .humanRequest(let requestID) = decision.source, let unanswerable = decision.unanswerable else { return nil }
            return (requestID, unanswerable.episode)
        }
        guard !pairs.isEmpty else { return }
        let ids = Set(decisions.map(\.id))
        busy.formUnion(ids)
        closeAllResult = nil
        defer { busy.subtract(ids) }
        do {
            let outcome = try await model.client.decisionCloseUnanswerable(pairs)
            closeAllResult = (outcome.skipped.isEmpty, FleetDecisions.closeAllText(outcome))
        } catch {
            closeAllResult = (false, error.localizedDescription)
        }
        await load(model.client)
        await model.refreshOperatorInbox(force: false, hostAliases: Set(decisions.map(\.host.alias)))
        await model.refreshFoldedQuestions(force: true)
    }

    /// Accepts, returns or withdraws a review item on this Mac's daemon.
    /// Another host's is decided on the dashboard, never from here.
    /// The asker is then told what was chosen (`FleetDecisionDelivery`).
    func decide(_ decision: FleetDecision, _ choice: FleetReviewChoice, model: AppModel) async -> Bool {
        guard case .review(let item) = decision.source else { return false }
        guard !decision.decidedOnDashboard else {
            failures[decision.id] = String(localized: "Decide this result on the dashboard.")
            return false
        }
        return await settle(
            decision, choice,
            record: {
                await self.record(decision, model: model) {
                    _ = try await model.client.decideReview(
                        id: item.id, generation: item.generation, key: self.submissionKey(decision, item, choice),
                        disposition: choice.disposition, note: choice.recordedNote
                    )
                }
            },
            tell: { try await model.tellAsker($0, $1) }
        )
    }

    /// What became of telling askers, the newest first.
    @Published private(set) var outcomes: [FleetDecisionOutcome] = []
    /// Reviews being recorded or whose asker is being told.
    private var settling: Set<String> = []
    /// Reviews this app recorded: a card still on screen after its record
    /// (a queue read that failed) neither records nor tells again.
    private var recorded: Set<String> = []

    /// One key for one decision of one round, so that a retry after a lost
    /// answer is the same decision to tendd, and another choice is not.
    private var submissionKeys: [String: UUID] = [:]

    func submissionKey(_ decision: FleetDecision, _ item: TendReviewItem, _ choice: FleetReviewChoice) -> UUID {
        let submission = "\(decision.id)|\(item.generation)|\(choice.disposition.rawValue)|\(choice.recordedNote ?? "")"
        let key = submissionKeys[submission] ?? UUID()
        submissionKeys[submission] = key
        return key
    }

    func dismissOutcome(_ id: String) {
        outcomes.removeAll { $0.id == id }
    }

    /// Records the choice, then tells the asker at most once: a failed record
    /// tells nobody and can be tried again, and a failed send is said, never
    /// repeated or recorded twice. True when it was recorded.
    func settle(
        _ decision: FleetDecision,
        _ choice: FleetReviewChoice,
        record: () async -> Bool,
        tell: (String, FleetDecisionRecipient) async throws -> Void
    ) async -> Bool {
        guard settling.insert(decision.id).inserted else { return false }
        defer { settling.remove(decision.id) }
        // A returned result filed again is a new round of the same review.
        guard case .review(let item) = decision.source else { return false }
        let round = "\(decision.id)|\(item.generation)"
        guard !recorded.contains(round) else {
            failures[decision.id] = String(localized: "You already decided this.")
            return false
        }
        guard await record() else { return false }
        recorded.insert(round)
        guard let text = FleetDecisionDelivery.message(summary: decision.summary, choice: choice) else { return true }
        var problem: String?
        var name = FleetDecisionDelivery.name(decision, hosted: nil)
        switch choice.reach {
        case .away(let reason):
            problem = reason
        case .ready(let recipient):
            name = recipient.name
            do {
                try await tell(text, recipient)
            } catch {
                problem = error.localizedDescription
            }
        }
        outcomes = FleetDecisionOutcome.adding(
            FleetDecisionOutcome(id: decision.id, name: name, agentID: decision.askerAgentID, title: decision.title, problem: problem),
            to: outcomes
        )
        return true
    }

    func record(_ decision: FleetDecision, model: AppModel, _ body: () async throws -> Void) async -> Bool {
        busy.insert(decision.id)
        failures[decision.id] = nil
        defer { busy.remove(decision.id) }
        var succeeded = true
        do {
            try await body()
        } catch {
            failures[decision.id] = error.localizedDescription
            succeeded = false
        }
        // Either way, show where it stands now: decided here, or already
        // decided elsewhere.
        await load(model.client)
        return succeeded
    }
}

/// A question this app answered or declined, kept hidden until its host
/// was read back on both sides: a queue read and a mailbox read that each
/// started after the write and went through. Either one read earlier, or
/// failing, may still offer it as pending.
struct FleetWrittenQuestion: Equatable, Sendable {
    let host: String
    let local: Bool
    /// The feed's queue read generation at the write.
    let queueAfter: UInt64
    /// `AppModel.inboxReadsStarted` at the write.
    let mailboxAfter: UInt64
    var queueRead = false
    var mailboxRead = false

    var isReadBack: Bool { queueRead && mailboxRead }
}

/// What a decision card's composer is for (apps/shared/Design/CARDS.md).
enum FleetComposerMode: Sendable, Equatable {
    /// A question's answer, or a review accepted with the option chosen.
    case answer
    /// A question declined, or a review returned; the text is optional.
    case decline
}

/// One decision's answer: open or not, what it is for, and the text typed
/// so far, which a closed answer keeps for when it is reopened. Each card
/// watches only its own, so typing redraws one card.
@MainActor
final class FleetDecisionDraft: ObservableObject {
    /// For cards with no shared draft (previews, tests): never changes.
    static let detached = FleetDecisionDraft(id: "", owner: nil)

    let id: String
    fileprivate weak var owner: FleetDecisionDrafts?
    @Published fileprivate(set) var isOpen = false
    @Published fileprivate(set) var text: String?
    @Published fileprivate(set) var mode: FleetComposerMode = .answer
    /// The review option the person chose, apart from their note: Accept
    /// sends it as the option, never as text they can edit.
    @Published fileprivate(set) var option: String?
    /// Whether the asker could take words when this composer opened, and
    /// which session at which pane it was.
    @Published fileprivate(set) var reach: FleetDecisionReach?

    fileprivate init(id: String, owner: FleetDecisionDrafts?) {
        self.id = id
        self.owner = owner
    }

    /// The answer field's text, nil while it is closed.
    var value: String? { isOpen ? (text ?? "") : nil }

    /// Opens, types into or (nil) closes the composer. A `mode` other
    /// than the one it is in starts it afresh with `value`; nil keeps it.
    func update(_ value: String?, mode: FleetComposerMode? = nil) {
        owner?.set(value, mode: mode, for: id)
    }

    /// Opens the Accept composer for a review with `option` chosen and an
    /// empty, optional note.
    func choose(_ option: String) {
        owner?.choose(option, for: id)
    }

    /// The asker as it is while the composer opens; one already open keeps
    /// what it opened with.
    func capture(_ now: FleetDecisionReach?) {
        if !isOpen, reach != now { reach = now }
    }

    /// Accepting without an option: the note stays, the choice goes.
    func clearOption() {
        if option != nil { option = nil }
    }
}

/// Every card's answer, with one open at a time across Home and the Review
/// sheet.
@MainActor
final class FleetDecisionDrafts {
    private var rows: [String: FleetDecisionDraft] = [:]
    private var openID: String?

    func row(for id: String) -> FleetDecisionDraft {
        if let row = rows[id] { return row }
        let row = FleetDecisionDraft(id: id, owner: self)
        rows[id] = row
        return row
    }

    func binding(for id: String, mode: FleetComposerMode? = nil) -> Binding<String?> {
        let row = row(for: id)
        return Binding(get: { row.value }, set: { row.update($0, mode: mode) })
    }

    /// The decisions with a row, for tests.
    var ids: Set<String> { Set(rows.keys) }

    /// Forgets the rows of decisions that are gone, so answered and
    /// withdrawn decisions do not pile up for the app's lifetime. The open
    /// answer stays even if its decision is missing from one merge: a
    /// queue that briefly fails to list it must not lose what is typed.
    func prune(keeping ids: Set<String>) {
        guard rows.keys.contains(where: { !ids.contains($0) && $0 != openID }) else { return }
        rows = rows.filter { ids.contains($0.key) || $0.key == openID }
    }

    fileprivate func set(_ value: String?, mode: FleetComposerMode?, for id: String) {
        let row = row(for: id)
        if let value {
            // Another purpose starts afresh: an answer typed earlier is not
            // a reason to decline with, nor the other way round.
            let switching = mode.map { $0 != row.mode } ?? false
            // Reopening keeps what was typed before; an option (a non-empty
            // value) replaces it on purpose.
            let reopening = openID != id && value.isEmpty && !switching
            if openID != id {
                if let openID, let open = rows[openID], open.isOpen { open.isOpen = false }
                openID = id
            }
            if let mode, row.mode != mode {
                row.mode = mode
                if row.option != nil { row.option = nil }
            }
            if !(reopening && row.text != nil), row.text != value { row.text = value }
            if !row.isOpen { row.isOpen = true }
        } else if openID == id {
            openID = nil
            if row.isOpen { row.isOpen = false }
            if row.text != nil { row.text = nil }
            if row.mode != .answer { row.mode = .answer }
            if row.option != nil { row.option = nil }
        }
    }

    fileprivate func choose(_ option: String, for id: String) {
        let row = row(for: id)
        set("", mode: .answer, for: id)
        // Another option is a new decision: the note starts afresh.
        if row.option != option {
            row.option = option
            if row.text != "" { row.text = "" }
        }
    }
}

extension FleetDecisions {
    /// What a Close all did, in words.
    static func closeAllText(_ outcome: TendCloseOutcome) -> String {
        let closed = outcome.closed.count == 1
            ? String(localized: "Closed 1 question.")
            : String(localized: "Closed \(outcome.closed.count) questions.")
        guard !outcome.skipped.isEmpty else { return closed }
        let reasons = outcome.skipped.map { "\($0.requestID) (\($0.reason))" }.joined(separator: "; ")
        return closed + " " + String(localized: "Skipped \(outcome.skipped.count): \(reasons)")
    }

    /// The reply a question declined without a reason gets. In English: it
    /// is read by the asking agent, not shown to the person.
    static let declinedBody = "The person declined this question from Tend without answering it. Do not wait for an answer to it; ask again only if it still matters."

    /// What the asker reads when the person declines: their reason, or the
    /// standard text when they gave none (CARDS.md: the reason is optional).
    static func declineBody(_ reason: String) -> String {
        let trimmed = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? declinedBody : trimmed
    }

    /// A review's note: nil when the person typed none, so Accept and
    /// Return go without one (CARDS.md: the note is optional).
    static func reviewNote(_ text: String) -> String? {
        decisionNote(option: nil, note: text)
    }

    /// The note an Accept with a chosen option records, as tendd's
    /// `review::decision_note` writes it for the dashboard and the Fleet
    /// relay: `chose: X`, then the person's own words. This Mac's
    /// `review_dispose` carries no option field, so the option goes in
    /// the note in tendd's own format.
    static func decisionNote(option: String?, note: String) -> String? {
        let trimmed = note.trimmingCharacters(in: .whitespacesAndNewlines)
        switch (option, trimmed.isEmpty) {
        case (let option?, false): return "chose: \(option)\n\(trimmed)"
        case (let option?, true): return "chose: \(option)"
        case (nil, false): return trimmed
        case (nil, true): return nil
        }
    }

    /// A decision card's meta line: asker · host · project. The host is
    /// always named, as on a work unit's card.
    static func metaLine(_ decision: FleetDecision) -> String {
        [decision.asker, decision.host.alias, decision.project].compactMap { $0 }.joined(separator: " · ")
    }

    /// Whether a composer's primary button can send `text`: only a
    /// question's answer needs some; a reason or a note is optional.
    static func canSend(_ mode: FleetComposerMode, isQuestion: Bool, text: String) -> Bool {
        guard mode == .answer, isQuestion else { return true }
        return !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    /// Fills in each decision's asking agent (its checkout and repository)
    /// from the agents Home sees on the same host.
    static func attachAskers(_ decisions: [FleetDecision], agents: [TendHostedAgent]) -> [FleetDecision] {
        attachAskers(decisions, index: TendHostedAgentIndex(agents))
    }

    static func attachAskers(_ decisions: [FleetDecision], index: TendHostedAgentIndex) -> [FleetDecision] {
        decisions.map { decision in
            guard let session = decision.askerSessionID else { return decision }
            var decision = decision
            guard let agent = index.agent(host: decision.host.alias, session: session) else {
                decision.askerUnlisted = isUnlisted(decision, session: session, index: index)
                return decision
            }
            decision.askerAgentID = agent.id
            decision.askerCwd = agent.agent.cwd
            decision.askerProject = agent.pane?.workIdentity?.workspaceID
            return decision
        }
    }

    /// An agent's own question whose session its host does not list. Only
    /// on a host whose agents Home has (a disconnected host lists none), and
    /// never for tendd's own items or an address still waiting for its
    /// session (`pending-pane:`), which no agent row carries.
    static func isUnlisted(_ decision: FleetDecision, session: String, index: TendHostedAgentIndex) -> Bool {
        decision.isHumanRequest && !decision.isSystemAsk
            && !session.hasPrefix("pending-pane:")
            && index.hosts.contains(decision.host.alias)
    }
}

extension AppModel {
    /// The host and a pane on it to reach its console mailbox through, the
    /// way the Inbox reads it.
    func consoleRoute(hostAlias: String) -> (host: TendFleetHostIdentity, pane: TendPaneInfo)? {
        if let watch = executionSnapshot.watchHosts.first(where: { $0.host.alias == hostAlias }) {
            let pane = watch.sessions.flatMap(\.windows).flatMap(\.panes).first?.pane ?? .operatorRoute
            return (watch.host.identity, pane)
        }
        guard let host = fleetHosts.first(where: { $0.alias == hostAlias }) else { return nil }
        return (host.identity, .operatorRoute)
    }
}

// MARK: - Evidence

/// A recorded revision to open in Changes.
struct FleetRevisionTarget: Identifiable, Hashable, Sendable {
    let repo: String
    let revision: ChangesRevision
    var id: String { "\(repo)\n\(revision.label)" }
}

/// What one click on a piece of evidence does.
enum FleetEvidenceAction: Equatable, Sendable {
    case changes(FleetRevisionTarget)
    case url(URL)
    case reveal(String)
    /// Shown, not openable from here, with the reason.
    case unavailable(String)

    /// Commits and ranges open in Changes on this Mac's checkout: the one
    /// the asker recorded, else the asking agent's working directory. A
    /// pull request opens in the browser; a path is revealed in Finder.
    static func of(_ evidence: TendEvidence, decision: FleetDecision) -> FleetEvidenceAction {
        func revision(_ revision: ChangesRevision?, repo: String?) -> FleetEvidenceAction {
            guard let revision else { return .unavailable(String(localized: "Not a revision Tend can read")) }
            guard revision.comparesCommits else { return .unavailable(ChangesRevision.workingTreeReason) }
            guard decision.host.local else {
                return .unavailable(String(localized: "On \(decision.host.alias); Changes reads this Mac's checkouts"))
            }
            guard let repo = (repo ?? decision.askerCwd)?.trimmingCharacters(in: .whitespaces), repo.hasPrefix("/") else {
                return .unavailable(String(localized: "No checkout recorded"))
            }
            return .changes(FleetRevisionTarget(repo: repo, revision: revision))
        }
        switch evidence {
        case .commit(let sha, let repo):
            return revision(ChangesRevision(commit: sha), repo: repo)
        case .diff(let range, let repo):
            return revision(ChangesRevision(range: range), repo: repo)
        case .pullRequest(let url):
            guard let url = URL(string: url), ["https", "http"].contains(url.scheme?.lowercased() ?? "") else {
                return .unavailable(String(localized: "Not a web address"))
            }
            return .url(url)
        case .path(let path):
            guard decision.host.local else {
                return .unavailable(String(localized: "On \(decision.host.alias); Changes reads this Mac's checkouts"))
            }
            guard path.hasPrefix("/") else { return .unavailable(String(localized: "Not an absolute path")) }
            return .reveal(path)
        case .test(let command, let passed, let tail):
            let verdict = switch passed {
            case true?: String(localized: "Passed")
            case false?: String(localized: "Failed")
            case nil: String(localized: "Result not recorded")
            }
            return .unavailable([verdict + ": " + command, tail].compactMap { $0 }.joined(separator: "\n\n"))
        }
    }
}

/// Evidence chips open the artifact or explain why it cannot be opened here.
struct FleetEvidenceChips: View {
    let decision: FleetDecision
    let openRevision: (FleetRevisionTarget) -> Void
    @State private var detailIndex: Int?

    var body: some View {
        PipelineFlowLayout(spacing: 5) {
            ForEach(Array(decision.evidence.enumerated()), id: \.offset) { index, evidence in
                chip(evidence, action: FleetEvidenceAction.of(evidence, decision: decision), index: index)
            }
        }
    }

    private func tint(_ evidence: TendEvidence) -> Color {
        if case .test(_, let passed, _) = evidence {
            switch passed {
            case true?: return .green
            case false?: return .red
            case nil: return .secondary
            }
        }
        return .accentColor
    }

    @ViewBuilder
    private func chip(_ evidence: TendEvidence, action: FleetEvidenceAction, index: Int) -> some View {
        let label = Label {
            Text(verbatim: evidence.label)
                .lineLimit(1)
                .truncationMode(.middle)
        } icon: {
            Image(systemName: evidence.systemImage)
        }
        .font(TendType.label)
        .frame(maxWidth: 220)
        .fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, 7)
        .padding(.vertical, 2)
        switch action {
        case .unavailable(let reason):
            Button {
                detailIndex = index
            } label: {
                label
                    .foregroundStyle(tint(evidence) == .accentColor ? Color.secondary : tint(evidence))
                    .background(Color.secondary.opacity(0.1), in: Capsule())
            }
            .buttonStyle(.plain)
            .help(reason)
            .accessibilityHint("Show evidence details")
            .popover(isPresented: Binding(
                get: { detailIndex == index },
                set: { if !$0, detailIndex == index { detailIndex = nil } }
            )) {
                ScrollView {
                    Text(verbatim: reason)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(12)
                }
                .frame(minWidth: 320, maxWidth: 320, idealHeight: 110, maxHeight: 220)
            }
        case .changes(let target):
            Button { openRevision(target) } label: {
                label.background(Color.accentColor.opacity(0.12), in: Capsule())
            }
            .buttonStyle(.plain)
            .foregroundStyle(Color.accentColor)
            .help(String(localized: "Open \(target.revision.label) in Changes"))
        case .url(let url):
            Button { NSWorkspace.shared.open(url) } label: {
                label.background(Color.accentColor.opacity(0.12), in: Capsule())
            }
            .buttonStyle(.plain)
            .foregroundStyle(Color.accentColor)
            .help(url.absoluteString)
        case .reveal(let path):
            Button { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)]) } label: {
                label.background(Color.accentColor.opacity(0.12), in: Capsule())
            }
            .buttonStyle(.plain)
            .foregroundStyle(Color.accentColor)
            .help(path)
        }
    }
}

// MARK: - Checks

/// The Work's declared checks as tendd ran them: a headline, then one line
/// per check; a failed check shows how it ended and the end of its output.
struct FleetVerificationChecks: View {
    let verification: TendVerification

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Label {
                Text(verbatim: verification.headline)
                    .fontWeight(.semibold)
            } icon: {
                Image(systemName: verification.passed ? "checkmark.seal.fill" : "xmark.seal.fill")
                    .foregroundStyle(verification.passed ? .green : .red)
            }
            ForEach(Array(verification.checks.enumerated()), id: \.offset) { _, check in
                VStack(alignment: .leading, spacing: 1) {
                    Label {
                        Text(verbatim: check.ending.map { "\(check.label) (\($0))" } ?? check.label)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    } icon: {
                        Image(systemName: check.passed ? "checkmark" : "xmark")
                            .foregroundStyle(check.passed ? .green : .red)
                    }
                    .help(check.command)
                    if !check.passed, !check.tail.isEmpty {
                        Text(verbatim: check.tail)
                            .font(TendType.monoSmall)
                            .foregroundStyle(.secondary)
                            .lineLimit(4)
                            .textSelection(.enabled)
                    }
                }
            }
        }
        .font(TendType.detail)
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
        .help(String(localized: "Checks tend ran itself, before the agent's own account"))
    }
}

// MARK: - Card

/// One decision: what to decide, the asker's options and recommendation,
/// the evidence, and the answer. An option fills the answer for a look
/// before it goes; nothing is sent on a single stray click.
struct FleetDecisionCard: View {
    let decision: FleetDecision
    var busy = false
    var failure: String?
    let openRevision: (FleetRevisionTarget) -> Void
    /// Replies to a human request; true when it was recorded.
    let answer: (String) async -> Bool
    /// Disposes a review item, then tells its asker; true when it was
    /// recorded.
    let decide: (FleetReviewChoice) async -> Bool
    /// The agent a review's decision goes to; nil where none is known.
    let asker: FleetDecisionAsker?
    var openAsker: (() -> Void)?
    /// Declines a human request without an answer, with the person's
    /// reason (empty when they gave none); true when it was recorded.
    var decline: ((String) async -> Bool)?
    /// The dashboard tendd named: another host's review item is decided
    /// there (`FleetDecision.decidedOnDashboard`).
    var dashboard: URL?
    let evidenceModel: AppModel?
    let autoLoadChanges: Bool
    /// Opens with the answer field showing, for previews and tests.
    var initialAnswer: String?
    /// What that field is for, for previews and tests.
    var initialMode: FleetComposerMode
    /// The review option chosen with it, for previews and tests.
    var initialOption: String?
    /// The open answer, shared by every card so only one composer (and one
    /// ⌘↩ Send) exists at a time; a card without one keeps its own.
    @ObservedObject private var draft: FleetDecisionDraft
    private let sharesDraft: Bool
    @State private var localDraft: String?
    @State private var localMode: FleetComposerMode = .answer
    @State private var localOption: String?
    @State private var localReach: FleetDecisionReach?

    init(
        decision: FleetDecision,
        busy: Bool = false,
        failure: String? = nil,
        openRevision: @escaping (FleetRevisionTarget) -> Void,
        answer: @escaping (String) async -> Bool,
        decide: @escaping (FleetReviewChoice) async -> Bool,
        asker: FleetDecisionAsker? = nil,
        openAsker: (() -> Void)? = nil,
        decline: ((String) async -> Bool)? = nil,
        dashboard: URL? = nil,
        initialAnswer: String? = nil,
        initialMode: FleetComposerMode = .answer,
        initialOption: String? = nil,
        draft: FleetDecisionDraft? = nil,
        evidenceModel: AppModel? = nil,
        autoLoadChanges: Bool = false
    ) {
        self.decision = decision
        self.busy = busy
        self.failure = failure
        self.openRevision = openRevision
        self.answer = answer
        self.decide = decide
        self.asker = asker
        self.openAsker = openAsker
        self.decline = decline
        self.dashboard = dashboard
        self.evidenceModel = evidenceModel
        self.autoLoadChanges = autoLoadChanges
        self.initialAnswer = initialAnswer
        self.initialMode = initialMode
        self.initialOption = initialOption
        _draft = ObservedObject(wrappedValue: draft ?? .detached)
        sharesDraft = draft != nil
    }

    private var composing: String? {
        get { sharesDraft ? draft.value : localDraft }
        nonmutating set {
            if sharesDraft {
                draft.update(newValue)
            } else {
                localDraft = newValue
                if newValue == nil { localOption = nil }
            }
        }
    }
    @Environment(\.colorScheme) private var colorScheme

    private var answerText: String { composing ?? initialAnswer ?? "" }
    private var isComposing: Bool { composing != nil || initialAnswer != nil }

    /// What the open composer is for.
    private var composerMode: FleetComposerMode {
        if composing == nil, initialAnswer != nil { return initialMode }
        return sharesDraft ? draft.mode : localMode
    }

    /// The review option chosen in the open composer.
    private var chosenOption: String? {
        if composing == nil, initialAnswer != nil { return initialOption }
        return sharesDraft ? draft.option : localOption
    }

    /// A review's option: the Accept composer with it shown apart from
    /// the note, which stays empty and optional.
    private func choose(_ option: String) {
        captureAsker()
        if sharesDraft {
            draft.choose(option)
        } else {
            let kept = localMode == .answer && localOption == option ? localDraft : nil
            localMode = .answer
            localOption = option
            localDraft = kept ?? ""
        }
    }

    /// Opens the composer for `mode`, filled with `text`.
    private func compose(_ mode: FleetComposerMode, _ text: String = "") {
        captureAsker()
        if sharesDraft {
            draft.update(text, mode: mode)
        } else {
            // As the shared draft does: reopening keeps the text, another
            // purpose starts afresh.
            let kept = localMode == mode && text.isEmpty ? localDraft : nil
            if localMode != mode { localOption = nil }
            localMode = mode
            localDraft = kept ?? text
        }
    }

    private func captureAsker() {
        guard !decision.isHumanRequest else { return }
        if sharesDraft {
            draft.capture(asker?.reach)
        } else if localDraft == nil {
            localReach = asker?.reach
        }
    }

    private var askerNow: FleetDecisionReach { asker?.reach ?? .away(FleetDecisionDelivery.unseen) }

    /// Whether the open composer's words can go to the asker: it could take
    /// them when the composer opened and has not moved since.
    private var composerReach: FleetDecisionReach {
        if composing == nil { return askerNow }
        return .current(opened: (sharesDraft ? draft.reach : localReach) ?? askerNow, now: askerNow)
    }

    private var askerName: String { asker?.name ?? FleetDecisionDelivery.name(decision, hosted: nil) }

    private func caption(_ reach: FleetDecisionReach, returning: Bool) -> some View {
        Text(verbatim: FleetDecisionDelivery.caption(
            name: askerName, isReady: reach.isReady, returning: returning,
            mayClose: FleetDecisionDelivery.mayCloseTask(decision)
        ))
        .font(TendType.meta)
        .foregroundStyle(.secondary)
        .fixedSize(horizontal: false, vertical: true)
    }

    /// Withdraw: only a review this Mac decides.
    private var canWithdraw: Bool {
        if case .review = decision.source { return !decision.decidedElsewhere }
        return false
    }

    @Environment(\.fleetCardEmphasis) private var emphasis

    var body: some View {
        Group {
            if emphasis {
                emphasisBody
            } else {
                plainBody
            }
        }
        .disabled(busy)
        .contextMenu {
            if let openAsker {
                Button("Open Agent", action: openAsker)
            }
            if let link = dashboardLink {
                Button("Open Review in Browser") { NSWorkspace.shared.open(link) }
            } else if canWithdraw {
                if canAcceptPlainly {
                    Button("Accept Without Choosing", action: acceptPlainly)
                }
                Button("Withdraw") { Task { _ = await decide(FleetReviewChoice(disposition: .withdrawn)) } }
            }
            if decline != nil {
                Button("Decline Question…") { compose(.decline) }
            }
        }
    }

    /// The ⋯ at the right end of the kind row (CARDS.md): Withdraw for a
    /// review this Mac decides, and the asker to open. The context menu
    /// holds the same and more.
    @ViewBuilder
    private var overflow: some View {
        if canWithdraw || openAsker != nil {
            Menu {
                if let openAsker {
                    Button("Open Agent", action: openAsker)
                }
                if canAcceptPlainly {
                    Button("Accept Without Choosing", action: acceptPlainly)
                }
                if canWithdraw {
                    Button("Withdraw") { Task { _ = await decide(FleetReviewChoice(disposition: .withdrawn)) } }
                }
            } label: {
                Image(systemName: "ellipsis")
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .fixedSize()
            .help(String(localized: "More"))
            .accessibilityLabel(Text("More"))
        }
    }

    /// The kind row's in-flight mark.
    private var sending: some View {
        HStack(spacing: 4) {
            ProgressView().controlSize(.mini)
            Text("Sending…")
        }
    }

    private var plainBody: some View {
        VStack(alignment: .leading, spacing: 7) {
            header
            // What tend checked itself comes first; the asker's account
            // (title, recommendation, evidence) follows.
            if let verification = decision.verification {
                FleetVerificationChecks(verification: verification)
            }
            Text(verbatim: decision.title)
                .font(TendType.section)
                .lineLimit(4)
                .frame(maxWidth: .infinity, alignment: .leading)
                .textSelection(.enabled)
            account
            reviewChanges
            answering
            failureLabel
        }
        .padding(12)
        .background(TendSurfacePalette.workspace(for: colorScheme), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .strokeBorder(Color.orange.opacity(0.45), lineWidth: 1)
        )
    }

    /// Status emphasis: the kind, the question as a bold title, everything
    /// to decide with in an inset box, who and when on one line under it.
    private var emphasisBody: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 5) {
                Image(systemName: decision.isHumanRequest ? "questionmark.bubble.fill" : "checklist")
                Text(decision.isHumanRequest ? String(localized: "Question") : String(localized: "Review"))
                if busy { sending }
                Spacer(minLength: 4)
                overflow
            }
            .font(TendType.label)
            .foregroundStyle(TendInk.state(.orange, colorScheme))
            Text(verbatim: decision.title)
                .font(TendType.cardTitle)
                .foregroundStyle(TendInk.label(colorScheme))
                .lineLimit(4)
                .frame(maxWidth: .infinity, alignment: .leading)
                .textSelection(.enabled)
            FleetInsetBox {
                if let verification = decision.verification {
                    FleetVerificationChecks(verification: verification)
                }
                account
                reviewChanges
                answering
            }
            failureLabel
            // Asker · host · project, the time at the right end (CARDS.md).
            HStack(spacing: 6) {
                Text(verbatim: FleetDecisions.metaLine(decision))
                    .lineLimit(1)
                    .truncationMode(.middle)
                if decision.asksUnlisted(at: Date()) {
                    Text("Asker not listed")
                        .foregroundStyle(TendInk.state(.orange, colorScheme))
                        .lineLimit(1)
                        .help(String(localized: "The agent that asked is not listed on its host; it may have exited. Tend folds the question once it is sure the asker is gone."))
                }
                Spacer(minLength: 4)
                if let since = decision.since {
                    TendRelativeTime(since)
                        .monospacedDigit()
                        .fixedSize()
                }
            }
            .font(TendType.meta)
            .foregroundStyle(TendInk.secondary(colorScheme))
        }
        .padding(TendSpace.m)
        .modifier(FleetEmphasisCardFrame(lane: .needsYou))
    }

    /// The asker's account: the summary under the question, the
    /// recommendation, the evidence.
    @ViewBuilder
    private var account: some View {
        if let detail = decision.detail {
            Text(verbatim: detail)
                .font(TendType.detail)
                .foregroundStyle(.secondary)
                .lineLimit(3)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        if let recommendation = decision.recommendation {
            // Decision-bearing prose: Body, label ink.
            Label {
                Text(verbatim: recommendation)
                    .lineLimit(3)
            } icon: {
                Image(systemName: "lightbulb")
                    .foregroundStyle(TendInk.state(.orange, colorScheme))
            }
            .font(TendType.body)
            .foregroundStyle(TendInk.label(colorScheme))
            .frame(maxWidth: .infinity, alignment: .leading)
            .help(String(localized: "What the asker recommends"))
        }
        if !decision.evidence.isEmpty {
            FleetEvidenceChips(decision: decision, openRevision: openRevision)
        }
    }

    @ViewBuilder
    private var reviewChanges: some View {
        if let evidenceModel, case .review(let item) = decision.source {
            ResultChangesView(reviewID: item.id, host: decision.host, model: evidenceModel, autoLoad: autoLoadChanges, hasOptions: !decision.options.isEmpty)
        }
    }

    @ViewBuilder
    private var answering: some View {
        if isComposing {
            composer
        } else {
            actions
        }
    }

    @ViewBuilder
    private var failureLabel: some View {
        if let failure {
            Label(failure, systemImage: "exclamationmark.circle")
                .font(TendType.meta)
                .foregroundStyle(.red)
                .lineLimit(3)
        }
    }

    private var header: some View {
        HStack(spacing: 6) {
            Image(systemName: decision.isHumanRequest ? "questionmark.bubble" : "checklist")
                .foregroundStyle(.orange)
            Text(decision.isHumanRequest ? String(localized: "Question") : String(localized: "Review"))
                .fontWeight(.semibold)
            if let asker = decision.asker {
                Text(verbatim: asker)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            Text(verbatim: decision.host.alias)
                .lineLimit(1)
            if decision.asksUnlisted(at: Date()) {
                Text("Asker not listed")
                    .foregroundStyle(.orange)
                    .lineLimit(1)
                    .help(String(localized: "The agent that asked is not listed on its host; it may have exited. Tend folds the question once it is sure the asker is gone."))
            }
            Spacer(minLength: 4)
            if busy {
                sending
            } else if let since = decision.since {
                TendRelativeTime(since)
                    .monospacedDigit()
            }
            overflow
        }
        .font(TendType.meta)
        .foregroundStyle(.secondary)
    }

    /// This card on the dashboard's Needs you page, for another host's
    /// review item.
    private var dashboardLink: URL? {
        guard let dashboard else { return nil }
        if decision.recoversStartOnDashboard, case .humanRequest(let id) = decision.source {
            return TendDashboardLink.item(id, host: decision.host.alias, on: dashboard)
        }
        guard decision.decidedOnDashboard, !decision.observeOnly, case .review(let item) = decision.source else { return nil }
        return TendDashboardLink.item(item.id, host: decision.host.alias, on: dashboard)
    }

    /// Another host's review item, or a question on a host that only lets
    /// this Mac look: the person decides it on that host, or (a review of a
    /// host Home decides for) on the dashboard under its sign-in. This app never decides it
    /// itself; one line says where, with the dashboard when tendd names one.
    private var dashboardAction: some View {
        VStack(alignment: .leading, spacing: 6) {
            if decision.recoversStartOnDashboard, let link = dashboardLink {
                Button("Open Recovery in Browser") { NSWorkspace.shared.open(link) }
                    .buttonStyle(.tendSecondary)
            } else {
                Text("Decide this on \(decision.host.alias).")
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if !decision.recoversStartOnDashboard, let link = dashboardLink {
                Button("Open Review in Browser") { NSWorkspace.shared.open(link) }
                    .buttonStyle(.tendSecondary)
                    .help("Opens the dashboard in your browser. Sign in if prompted to return to this review.")
            }
        }
    }

    @ViewBuilder
    private var actions: some View {
        if decision.decidedElsewhere {
            dashboardAction
        } else {
            localActions
        }
    }

    private var localActions: some View {
        VStack(alignment: .leading, spacing: 6) {
            if !decision.options.isEmpty {
                // One full-width row per option: a long or multi-line option
                // wraps under its own number instead of being cut off.
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(Array(decision.options.enumerated()), id: \.offset) { index, option in
                        FleetDecisionOptionRow(number: index + 1, text: option) {
                            // A question's option fills its answer; a
                            // review's is chosen apart from the note.
                            if decision.isHumanRequest { compose(.answer, option) } else { choose(option) }
                        }
                    }
                }
                if !decision.isHumanRequest {
                    caption(askerNow, returning: false)
                }
            }
            otherActions
        }
    }

    /// CARDS.md's action row: Answer… (or Other… under the options) then
    /// Decline… for a question; Accept result and Return for changes for a review.
    private var otherActions: some View {
        PipelineFlowLayout(spacing: 6) {
            switch decision.source {
            case .humanRequest:
                Button(decision.options.isEmpty ? String(localized: "Answer…") : String(localized: "Other…")) {
                    compose(.answer)
                }
                .buttonStyle(decision.options.isEmpty ? TendButtonStyle.tendSecondary : TendButtonStyle.tendGhost)
                if decline != nil {
                    Button("Decline…") { compose(.decline) }
                        .buttonStyle(decision.asksUnlisted(at: Date()) ? TendButtonStyle.tendSecondary : TendButtonStyle.tendGhost)
                        .help(String(localized: "Close this question without answering it"))
                }
            case .review:
                // The asker's options are the ways to accept; accepting
                // without one is in the overflow menu.
                if decision.options.isEmpty {
                    Button("Accept result", action: acceptPlainly)
                        .buttonStyle(.tendSecondary)
                }
                Button("Return for changes") { compose(.decline) }
                    .buttonStyle(.tendGhost)
            }
        }
    }

    private func acceptPlainly() {
        guard case .review(let item) = decision.source else { return }
        if item.patchIncomplete != nil {
            // An option chosen before is not part of a plain accept.
            if sharesDraft { draft.clearOption() } else { localOption = nil }
            if composing == nil || composerMode != .answer { compose(.answer) }
        } else { Task { _ = await decide(FleetReviewChoice(disposition: .accepted)) } }
    }

    /// Accepting without one of the asker's options.
    private var canAcceptPlainly: Bool {
        if case .review = decision.source { return !decision.decidedElsewhere && !decision.options.isEmpty }
        return false
    }

    private var composerPlaceholder: String {
        switch (decision.isHumanRequest, composerMode) {
        case (true, .answer): String(localized: "Your answer")
        case (true, .decline): String(localized: "Reason (optional)")
        case (false, _): String(localized: "Note for the asker (optional)")
        }
    }

    private var composer: some View {
        let text = Binding(get: { answerText }, set: { composing = $0 })
        let mode = composerMode
        let canSend = FleetDecisions.canSend(mode, isQuestion: decision.isHumanRequest, text: answerText)
        let reach = composerReach
        return VStack(alignment: .leading, spacing: 6) {
            if !decision.isHumanRequest, mode == .answer, let chosenOption {
                Label {
                    Text("Your choice: \(chosenOption)")
                        .fixedSize(horizontal: false, vertical: true)
                } icon: {
                    Image(systemName: "checkmark.circle")
                }
                .font(TendType.body)
                .foregroundStyle(TendInk.label(colorScheme))
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            if mode == .answer, let patchIssue {
                Text(verbatim: patchIssue).font(TendType.detail).fixedSize(horizontal: false, vertical: true)
            }
            TextField(composerPlaceholder, text: text, axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .lineLimit(1...5)
            if !decision.isHumanRequest,
               FleetDecisionDelivery.message(summary: decision.summary, choice: reviewChoice(mode, reach)) != nil {
                caption(reach, returning: mode == .decline)
            }
            HStack(spacing: 6) {
                Spacer(minLength: 0)
                Button("Cancel") { composing = nil }
                    .buttonStyle(.tendGhost)
                switch (decision.source, mode) {
                case (.humanRequest, .answer):
                    Button("Send") { submit { await answer(answerText) } }
                        .buttonStyle(.tendPrimary)
                        .disabled(!canSend)
                        .keyboardShortcut(.return, modifiers: .command)
                case (.humanRequest, .decline):
                    Button("Decline") { submit { await decline?(answerText) ?? false } }
                        .buttonStyle(.tendPrimary)
                        .keyboardShortcut(.return, modifiers: .command)
                case (.review, .answer):
                    Button(acceptTitle(reach)) { submit { await decide(reviewChoice(mode, reach)) } }
                        .buttonStyle(.tendPrimary)
                        .keyboardShortcut(.return, modifiers: .command)
                case (.review, .decline):
                    Button(returnTitle(reach)) { submit { await decide(reviewChoice(mode, reach)) } }
                        .buttonStyle(.tendPrimary)
                        .keyboardShortcut(.return, modifiers: .command)
                }
            }
        }
    }

    /// What the open composer decides.
    private func reviewChoice(_ mode: FleetComposerMode, _ reach: FleetDecisionReach) -> FleetReviewChoice {
        var incomplete = false
        if case .review(let item) = decision.source { incomplete = item.patchIncomplete != nil }
        return FleetReviewChoice(
            disposition: mode == .decline ? .returned : incomplete ? .acceptIncomplete : .accepted,
            option: mode == .answer ? chosenOption : nil,
            note: answerText,
            reach: reach
        )
    }

    /// What is missing from the result's patch, said before it is accepted.
    /// A result that never had one says so in one line, and one that only
    /// asks for a choice does not say it at all.
    private var patchIssue: String? {
        guard case .review(let item) = decision.source, let issue = item.patchIncomplete else { return nil }
        guard FleetDecisionDelivery.hasNoPatch(issue) else { return issue }
        return decision.options.isEmpty ? String(localized: "No verified patch is available.") : nil
    }

    /// The accept button says where the choice goes, unless part of a patch
    /// is missing: that is what the person agrees to.
    private func acceptTitle(_ reach: FleetDecisionReach) -> String {
        let tells = reach.isReady
            && FleetDecisionDelivery.message(summary: decision.summary, choice: reviewChoice(.answer, reach)) != nil
        if patchIssue != nil {
            return tells
                ? String(localized: "Accept incomplete patch and tell \(askerName)")
                : String(localized: "Accept without a complete patch")
        }
        return tells ? String(localized: "Send to \(askerName)") : String(localized: "Accept result")
    }

    private func returnTitle(_ reach: FleetDecisionReach) -> String {
        reach.isReady ? String(localized: "Return to \(askerName)") : String(localized: "Return for changes")
    }

    private func submit(_ send: @escaping () async -> Bool) {
        Task {
            if await send() { composing = nil }
        }
    }
}

/// One of the asker's options on a decision card: its number, then its
/// whole text wrapped beside it. A click fills the answer for a look
/// before it goes.
struct FleetDecisionOptionRow: View {
    let number: Int
    let text: String
    let choose: () -> Void
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.isEnabled) private var isEnabled
    @State private var hovering = false

    var body: some View {
        Button(action: choose) {
            HStack(alignment: .top, spacing: 8) {
                Text(verbatim: "\(number)")
                    .font(TendType.label.weight(.semibold).monospacedDigit())
                    .foregroundStyle(TendInk.label(colorScheme))
                    .frame(width: 18, height: 18)
                    .background(TendInk.control(colorScheme), in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                Text(verbatim: text)
                    .font(TendType.body)
                    .foregroundStyle(.primary)
                    .multilineTextAlignment(.leading)
                    .lineLimit(nil)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    // The first line centred on the number badge.
                    .padding(.top, 1)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
            .contentShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
        }
        .buttonStyle(.plain)
        // A soft fill, no outline (an outline again under Increase
        // Contrast), so the options read as one group of choices.
        .background(
            RoundedRectangle(cornerRadius: TendRadius.group, style: .continuous)
                .fill(hovering ? TendInk.selection(colorScheme) : TendInk.control(colorScheme))
        )
        .overlay(
            RoundedRectangle(cornerRadius: TendRadius.group, style: .continuous)
                .strokeBorder(contrast == .increased ? TendTheme.inputBorder(colorScheme) : .clear, lineWidth: 1)
        )
        .opacity(isEnabled ? 1 : 0.45)
        .onHover { hovering = $0 && isEnabled }
        .help(String(localized: "Answer with this option; you see it before it is sent"))
        .accessibilityLabel(Text(verbatim: "\(number). \(text)"))
    }
}
