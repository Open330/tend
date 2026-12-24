// What the app knows and does: the pairing, the queue per host, the
// history, and the two ways to decide. Every decision goes to the
// dashboard's own routes (`/api/decisions/*`), the ones `/needs` uses, so
// it is checked and audited there exactly like a decision from the web.
import CryptoKit
import Foundation
import Observation
import SwiftUI
import UIKit

/// One item waiting on the person, as the app draws it.
struct PendingDecision: Identifiable, Hashable, Sendable {
    var patchIncomplete: String? {
        guard case .result(let item) = kind else { return nil }
        return item.patchIncomplete
    }

    enum Kind: Hashable, Sendable {
        case question(TendHumanRequestEntry)
        case result(TendReviewItem)
        case waiting(TendAgentWaitingEntry)
    }

    let kind: Kind
    let host: String
    let hostIsLocal: Bool
    /// Whether it can be answered or decided from here; otherwise it is
    /// shown and decided on its own host (an observe-only Fleet host, an
    /// older tend, or an agent waiting in its pane).
    let decidable: Bool
    var hostNode: String?
    /// An approval card (`action: "approval"`) this device approves or
    /// declines: on its own host, or on a Fleet host that takes the
    /// owner's verified decision (`owner_approvals` with
    /// `remote_approvals`). Otherwise it is decided on its host.
    var approvesHere = false
    /// Its asker said it only tells (`attention: "fyi"`): listed under FYI,
    /// outside Your turn and every badge, cleared with Seen. Only a
    /// question can be one; absent from an older tendd, it is a decision.
    var fyi = false
    var later: LaterCard?
    var older = false
    var mine = false
    var overdue = false

    var id: String {
        switch kind {
        case .question(let entry): "\(host)/q/\(entry.requestID)"
        case .result(let item): "\(host)/r/\(item.id)"
        case .waiting(let entry): "\(host)/w/\(entry.sessionID)"
        }
    }

    var turnCategory: TurnFilter {
        switch kind {
        case .question(let entry): .question(action: entry.action)
        case .result: .results
        case .waiting(let entry):
            .waiting(hasApproval: entry.providerApprovals?.isEmpty == false)
        }
    }

    var isQuestion: Bool { if case .question = kind { true } else { false } }

    /// A question asking for an approval: approved or declined, never
    /// answered with text (the web dashboard's Approve…/Decline…).
    var isApproval: Bool {
        if case .question(let entry) = kind { return entry.action == "approval" }
        return false
    }

    /// tendd's "did not start" items (`start_failed_card_v1`).
    static let startFailedSession = "tend:start-failed"

    /// A "did not start" item: its answers start an agent or change the
    /// task, which needs a device allowed to operate.
    var isStartItem: Bool {
        if case .question(let entry) = kind { return entry.fromSessionID == Self.startFailedSession }
        return false
    }

    var isRemoteStart: Bool { isStartItem && !hostIsLocal }

    /// Nobody can answer it: its asker is gone (`subject_check_v1`).
    var unanswerable: TendUnanswerable? {
        if case .question(let entry) = kind { return entry.unanswerable }
        return nil
    }

    var decision: TendDecision? {
        switch kind {
        case .question(let entry): entry.decision
        case .result(let item): item.decision
        case .waiting: nil
        }
    }

    var title: String {
        switch kind {
        case .question(let entry):
            entry.decision?.needed?.nonEmpty ?? entry.body
        case .result(let item):
            item.decision?.needed?.nonEmpty ?? item.summary
        case .waiting(let entry):
            entry.message?.nonEmpty ?? String(localized: "Waiting in its pane")
        }
    }

    /// The asker's own words under the title, when the title is the
    /// decision asked for.
    var detail: String? {
        switch kind {
        case .question(let entry):
            entry.decision?.needed?.nonEmpty == nil ? nil : entry.body
        case .result(let item):
            item.decision?.needed?.nonEmpty == nil ? nil : item.summary
        case .waiting: nil
        }
    }

    var options: [String] { decision?.options ?? [] }

    var recommendation: String? {
        decision?.recommendation?.trimmingCharacters(in: .whitespacesAndNewlines).nonEmpty
    }

    var evidence: [TendEvidence] {
        switch kind {
        case .question(let entry): entry.decision?.evidence ?? []
        case .result(let item): item.allEvidence
        case .waiting: []
        }
    }

    var verification: TendVerification? {
        if case .result(let item) = kind { return item.verification }
        return nil
    }

    var asker: String? {
        switch kind {
        case .question(let entry): entry.fromAlias ?? entry.workID ?? entry.fromPane
        // Who asked for the review (`impl`), as the Mac shows it; the
        // target only when the requester left no label.
        case .result(let item): item.requestedBy.label?.nonEmpty ?? item.target.text
        case .waiting(let entry): entry.agentKind
        }
    }

    var since: Date? {
        switch kind {
        case .question(let entry): Timestamp.parse(entry.createdAt)
        case .result(let item): item.requestedAt.flatMap(Timestamp.parse)
        case .waiting(let entry): Timestamp.parse(entry.since)
        }
    }

    /// A queue entry; `decidable` as its host's queue says (the board's
    /// `actionable`); `fyi` as its `attention` says (questions only).
    init(_ item: TendPendingItem, host: String, hostIsLocal: Bool, decidable: Bool, fyi: Bool = false) {
        let kind: Kind = switch item {
        case .humanRequest(let entry): .question(entry)
        case .review(let review): .result(review)
        case .agentWaiting(let entry): .waiting(entry)
        }
        // An agent waiting in its pane is answered there.
        if case .waiting = kind {
            self.init(kind: kind, host: host, hostIsLocal: hostIsLocal, decidable: false)
        } else {
            self.init(kind: kind, host: host, hostIsLocal: hostIsLocal, decidable: decidable, fyi: fyi)
        }
    }

    init(kind: Kind, host: String, hostIsLocal: Bool, decidable: Bool, hostNode: String? = nil, fyi: Bool = false, approvesHere: Bool? = nil) {
        self.kind = kind
        self.host = host
        self.hostIsLocal = hostIsLocal
        self.decidable = decidable
        self.hostNode = hostNode
        self.approvesHere = approvesHere ?? hostIsLocal
        // Only a question tells; one nobody can answer stays a question
        // (tendd's rule: Can't be answered wins).
        if case .question(let entry) = kind {
            self.fyi = fyi && entry.unanswerable == nil
        }
    }

    /// The request a question answers to; nil for a result or a pane.
    var requestID: String? {
        if case .question(let entry) = kind { return entry.requestID }
        return nil
    }

    /// A host's part of Your turn: its queue without the questions nobody
    /// can answer and without what only tells.
    static func waiting(_ section: HostQueue) -> [PendingDecision] {
        from(section).filter { $0.unanswerable == nil && !$0.fyi }
    }

    /// A host's FYIs, in its queue's order.
    static func fyi(_ section: HostQueue) -> [PendingDecision] {
        from(section).filter(\.fyi)
    }

    static func from(_ section: HostQueue) -> [PendingDecision] {
        section.queue.items.map { item in
            switch item {
            case .humanRequest(let entry):
                PendingDecision(kind: .question(entry), host: section.alias, hostIsLocal: section.local,
                                decidable: section.local || (section.control && (entry.fromSessionID != Self.startFailedSession || section.recoversStarts)),
                                hostNode: section.nodeID,
                                fyi: section.fyiRequests.contains(entry.requestID),
                                approvesHere: section.approvesHere)
            case .review(let review):
                PendingDecision(kind: .result(review), host: section.alias, hostIsLocal: section.local, decidable: section.local || section.decidesReviews,
                                hostNode: section.nodeID)
            case .agentWaiting(let entry):
                PendingDecision(kind: .waiting(entry), host: section.alias, hostIsLocal: section.local, decidable: false)
            }
        }
    }
}

/// One past decision, as the app draws it.
struct PastDecision: Identifiable, Hashable, Sendable {
    let item: TendDecidedItem
    let host: String
    var hostIsLocal = false
    var hostCanFinish = false
    /// When it was decided, parsed once here: sorts and the Finished
    /// window read it per comparison.
    let at: Date?

    init(item: TendDecidedItem, host: String, hostIsLocal: Bool = false, hostCanFinish: Bool = false) {
        self.item = item
        self.host = host
        self.hostIsLocal = hostIsLocal
        self.hostCanFinish = hostCanFinish
        at = switch item {
        case .review(let review): review.disposition.flatMap { Timestamp.parse($0.at) }
        case .humanAnswer(let answer): Timestamp.parse(answer.answeredAt)
        case .closedByTend(let closed): Timestamp.parse(closed.closedAt)
        }
    }

    var id: String {
        switch item {
        case .review(let review): "\(host)/r/\(review.id)"
        case .humanAnswer(let answer): "\(host)/q/\(answer.request.requestID)"
        case .closedByTend(let closed): "\(host)/c/\(closed.request.requestID)"
        }
    }

    var title: String {
        switch item {
        case .review(let review): review.decision?.needed?.nonEmpty ?? review.summary
        case .humanAnswer(let answer): answer.request.decision?.needed?.nonEmpty ?? answer.request.body
        case .closedByTend(let closed): closed.request.decision?.needed?.nonEmpty ?? closed.request.body
        }
    }

    /// The task an accepted result closed, with the host that owns it.
    var finishedTask: FinishedTask? {
        guard case .review(let review) = item, review.disposition?.kind == "accepted",
              review.workClose?.isDone == true, review.target.kind == "work",
              let workspace = review.target.workspace, let work = review.target.work else { return nil }
        return FinishedTask(workspace: workspace, work: work, title: review.summary,
                            host: host, remote: !hostIsLocal, hostCanFinish: hostIsLocal || hostCanFinish)
    }

    /// The Mac app's words: Accepted, Returned, Withdrawn, Answered, Declined.
    var outcome: String {
        switch item {
        case .review(let review):
            switch (review.homeAction, review.disposition?.kind) {
            case (.looksGood?, _): String(localized: "Reviewed")
            case (.sentBack?, _): String(localized: "Feedback sent")
            case (.answered?, _): String(localized: "Answered")
            case (nil, "accepted"): String(localized: "Accepted")
            case (nil, "returned"): String(localized: "Returned")
            case (nil, "withdrawn"): String(localized: "Withdrawn")
            default: review.disposition?.kind ?? String(localized: "Decided")
            }
        case .humanAnswer(let answer):
            answer.closure != nil ? String(localized: "Closed")
                : answer.status == "completed" ? String(localized: "Answered") : String(localized: "Declined")
        case .closedByTend: String(localized: "Closed by tend")
        }
    }

    var isPositive: Bool {
        switch item {
        case .review(let review): review.disposition?.kind == "accepted"
        case .humanAnswer(let answer): answer.status == "completed"
        case .closedByTend: false
        }
    }

    /// The answer, or the note recorded with the disposition.
    var text: String? {
        switch item {
        case .review(let review): review.disposition?.note?.nonEmpty
        case .humanAnswer(let answer): answer.closure?.text ?? answer.answer.nonEmpty
        case .closedByTend(let closed): closed.reasonDescription
        }
    }

    var by: String? {
        if case .review(let review) = item { return review.disposition?.by.label }
        return nil
    }

    /// The owner's paired device made this decision, as its host verified.
    var verifiedBy: TendVerifiedSender? {
        if case .humanAnswer(let answer) = item { return answer.verifiedBy }
        return nil
    }
}

enum Timestamp {
    /// Made once: a formatter costs far more to build than to use, and
    /// parse runs per row on every read. Formatters are not Sendable, and
    /// decoders call this from any thread, so one lock serialises them.
    private final class Parsers: @unchecked Sendable {
        private let lock = NSLock()
        private let fractional: ISO8601DateFormatter = {
            let formatter = ISO8601DateFormatter()
            formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
            return formatter
        }()
        private let whole = ISO8601DateFormatter()

        func parse(_ text: String) -> Date? {
            lock.withLock { fractional.date(from: text) ?? whole.date(from: text) }
        }
    }

    private static let parsers = Parsers()

    static func parse(_ text: String) -> Date? {
        parsers.parse(text)
    }
}

extension String {
    var nonEmpty: String? {
        let trimmed = trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : self
    }
}

@MainActor
@Observable
final class AppModel {
    enum Phase: Equatable {
        case unpaired
        /// Waiting for an operator to approve `userCode` on the dashboard.
        case waitingForApproval(origin: ServerOrigin, userCode: String, expires: Date)
        case paired(Pairing)
    }

    private(set) var phase: Phase
    private(set) var hosts: [HostQueue] = []
    /// Every host and its agents; nil until read, or when this device may
    /// only decide.
    private(set) var fleet: FleetSnapshot?
    /// Home's board (`/api/device/home`) when this device operates and the
    /// dashboard serves it; then the lanes, Your turn included, come from
    /// it, as on the Mac. nil otherwise: lanes from the queue and Fleet.
    private(set) var board: DeviceHome?
    /// Looks Good marks tendd confirmed (unit id to review key) that no
    /// board has shown yet: held over the board, as the Mac and the web
    /// do, until a board shows the unit reviewed, with another key, or
    /// not at all. A failed read after a mark never brings its card back.
    private(set) var heldMarks: [String: String] = [:]
    /// FYIs Seen here that tendd confirmed and the last read still listed:
    /// kept off screen until a read no longer lists them, so a failed
    /// refresh never brings a row back.
    private(set) var seenHeld: Set<String> = []
    /// What this device may do, as the dashboard last said.
    private(set) var scope: DeviceScope = .decide {
        didSet { if scope != oldValue { fenceEvidence() } }
    }
    /// Why the hosts could not be read (the queue may still be fine).
    private(set) var fleetProblem: String?
    /// What this dashboard serves the device beyond the hosts (`capture`,
    /// `work`), from `GET /api/device`.
    private(set) var features: Set<String> = []
    /// Bumped whenever this device's capabilities shrink: a device or
    /// Fleet read that started before then is stale and is dropped.
    private var capability = UUID() {
        didSet { fenceEvidence() }
    }
    private(set) var history: [HostHistory] = [] {
        didSet { if history != oldValue { past = Self.past(history) } }
    }
    /// Every decided item, newest first: kept with `history`, since views
    /// read it several times per render.
    private(set) var past: [PastDecision] = []
    private(set) var loaded = false
    private(set) var historyLoaded = false
    /// The last board and history reads both succeeded: a kept board or
    /// history from before a failed read is not a current reading
    /// (Home's first-run card needs one).
    private(set) var boardIsCurrent = false
    private(set) var historyIsCurrent = false
    private(set) var refreshing = false
    /// Why the last read failed; the last good queue stays on screen.
    private(set) var problem: String?
    private(set) var pairingProblem: String?
    /// The last pairing attempt failed because the dashboard did not answer
    /// in time (`DashboardError.timedOut`), so asking again may work.
    private(set) var pairingTimedOut = false
    private(set) var checkingPairing = false
    private(set) var pairingWorkStart: Bool?
    private(set) var pairingRequestedScope: DeviceScope = .decide
    /// What the last decision did, said once ("Answered.", "Accepted.").
    var outcome: String?
    /// The task an Accept just closed, while its Create PR / Clean up sheet
    /// is up.
    var finishedTask: FinishedTask?
    /// Per card: why its decision failed.
    private(set) var failures: [String: String] = [:]
    private(set) var busy: Set<String> = []
    /// Whether the dashboard takes a submission key and the item's
    /// generation with a decision (`decision_submission_v1`), from
    /// `GET /api/device`.
    private(set) var submitsDecisions = false
    /// Per card: the decision sent and its submission key, kept while it
    /// is not confirmed so every retry of it is the same submission.
    private var submissions: [String: (sent: String, key: String)] = [:]
    /// Keyed decisions kept across a relaunch until their receipt is read
    /// (KeptDecisions.swift), for the pairing in `keptScope`.
    @ObservationIgnored private var kept: [KeptDecision] = []
    @ObservationIgnored private var keptScope: String?
    /// The session whose kept decisions were already checked.
    @ObservationIgnored private var keptChecked: UUID?
    /// What the check on reopen said, atop Your turn.
    private(set) var keptNotices: [KeptNotice] = []
    /// Drafts given back to their cards by that check, by card.
    private(set) var restoredDrafts: [String: KeptDecision] = [:]
    /// Waits between automatic retries of a decision whose answer was lost.
    static var decisionRetryDelays: [UInt64] = [400_000_000, 1_500_000_000]
    /// What each reported result changed, one entry per host and review,
    /// kept across redraws until the device's access changes. Each view
    /// observes only its own entry.
    @ObservationIgnored private var evidenceEntries: [String: EvidenceEntry] = [:]

    private var pairingTask: Task<Void, Never>?
    /// Which pairing attempt may still change state: a newer attempt, a
    /// cancel or a pairing makes every older one's late answer a no-op.
    private var attempt = UUID()
    /// Which pairing the reads and decisions in flight belong to: after a
    /// sign-out or a new pairing, their late answers (a 401 included) are
    /// dropped instead of landing on the new one.
    private var session = UUID() {
        didSet {
            closeAllResult = nil
            fenceEvidence()
        }
    }
    /// Why Sign out could not unpair this device on the dashboard; the key
    /// is kept so it can be retried.
    private(set) var signOutProblem: String?
    /// Asking the dashboard again, for hosts and new work, while this
    /// device keeps its decide key: the old key works until the new one is
    /// issued, so a code nobody approves leaves the device as it was.
    struct Upgrade: Equatable {
        let origin: ServerOrigin
        let userCode: String
        let expires: Date
    }
    private(set) var upgrade: Upgrade?
    private(set) var upgradeProblem: String?
    /// Why this device decides only, when the app knows: the operator
    /// approved less than it asked for, or limited it later.
    enum ScopeNote: Equatable { case grantedLess, limited }
    private(set) var scopeNote: ScopeNote?
    /// Sign out is waiting for the dashboard; no upgrade may start.
    private(set) var signingOut = false
    /// Whether this dashboard sends notifications, from `GET /api/device`.
    private(set) var pushSupport: DeviceInfo.PushSupport?
    /// This phone's APNs token, as hex, once iOS gave one.
    private(set) var apnsToken: String?
    /// Why the last registration did not take, said in Settings.
    private(set) var pushProblem: String?
    /// The item a tapped notification names, opened once a fresh read of
    /// Your turn finds it.
    var pushFocus: PushPayload?
    /// The decision Your turn should scroll to and mark.
    var focusedDecision: String?
    var yourTurnShowsAll = false

    var yourTurnShowsMine: Bool { visibleBoard?.turnTargeting == true && !yourTurnShowsAll }
    /// Bumped when a notification asks for Home: the root view selects it
    /// and closes whatever detail covers it.
    private(set) var showHome = 0
    /// One push reconciliation at a time; another request while it runs
    /// makes it go round again with the latest wishes.
    private var pushSyncing = false
    private var pushSyncAgain = false
    /// What the host holds for this device, as far as the app knows: from
    /// `GET /api/device`, or from the last write's answer. Unknown (nil)
    /// while a write is out or after one failed, so the next sync sends.
    private var hostPushRegistration: DeviceInfo.HostPushRegistration??
    /// Bumped at every push write: a device read that started before one
    /// does not say what the host holds now.
    private var pushWrites = 0
    /// Push writes sent and not yet answered.
    private var pushWritesInFlight = 0
    /// When the last write was answered.
    private var pushWrittenAt = Date.distantPast
    /// How long a tend that does not report registrations is taken to
    /// still hold the last one written.
    static let legacyPushConfirmation: TimeInterval = 300

    init() {
        if ProcessInfo.processInfo.arguments.contains("-TendResetState") {
            CredentialStore.clear()
        }
        let stored = CredentialStore.load()
        phase = stored.map(Phase.paired) ?? .unpaired
        scope = stored?.scope ?? .decide
    }

    /// Whether this device may see hosts and agents.
    var operates: Bool { scope == .operate }
    /// Whether it can read an agent's recent output here.
    var canCapture: Bool { operates && features.contains("capture") }
    /// Whether it can start work here.
    var canStartWork: Bool { operates && features.contains("work") }
    /// Whether Home reads the daemon's board.
    var readsBoard: Bool { operates && features.contains("home") }
    /// Create PR and Clean up on an accepted task (`/api/device/tasks/…`).
    var canFinishTasks: Bool { operates && features.contains("task_finish") }
    /// The board, only while this device may read it.
    var readsDecisionBoard: Bool { !operates && features.contains("home_turn") }

    var visibleBoard: DeviceHome? {
        readsBoard || readsDecisionBoard ? board?.holding(heldMarks).hidingFYI(seenHeld) : nil
    }

    /// Re-read what the dashboard says this device is and may do. Scope
    /// only ever narrows for one key: an answer can never widen it, and an
    /// answer that started before a narrowing is dropped.
    func refreshDevice() async {
        guard let client else { return }
        let mine = session
        let generation = capability
        let writes = pushWrites
        let quiet = pushWritesInFlight == 0
        do {
            let info = try await client.device()
            guard session == mine, capability == generation else { return }
            pushSupport = info.push
            submitsDecisions = info.features.contains("decision_submission")
            let checksKept = info.features.contains("decision_submission_check")
            // Once per session, and only with something kept: no extra
            // round trip otherwise.
            await checkKept(supported: checksKept, session: mine)
            guard session == mine, capability == generation else { return }
            // A read that started before a write says nothing about now. An
            // older tend does not say at all: then the last write's answer
            // stands for a few minutes (one launch's burst), and a later
            // foregrounding sends again, so a row it dropped comes back.
            if quiet, pushWritesInFlight == 0, pushWrites == writes, !pushSyncing {
                if let held = info.pushRegistration {
                    hostPushRegistration = held
                } else if Date().timeIntervalSince(pushWrittenAt) > Self.legacyPushConfirmation {
                    hostPushRegistration = nil
                }
            }
            if info.scope == .decide, scope == .operate {
                narrow()
                features = info.features.intersection(["home_turn"])
                await syncPush()
                await refresh()
                return
            }
            let next = scope == .operate ? info.features : info.features.intersection(["home_turn"])
            let leavesBoard = readsBoard && !next.contains("home")
            features = next
            await syncPush()
            if leavesBoard {
                // The queue was not being read: never show its empty
                // fallback as all clear. Read it now.
                leaveBoard()
                await refresh()
            }
        } catch is CancellationError {
            return
        } catch {
            guard session == mine else { return }
            _ = handle(error, session: mine)
        }
    }

    var pairing: Pairing? {
        if case .paired(let pairing) = phase { return pairing }
        return nil
    }

    private var client: DashboardClient? {
        pairing.map { DashboardClient(origin: $0.origin, token: $0.token) }
    }

    var pending: [PendingDecision] {
        visibleBoard?.decisions ?? hosts.flatMap(PendingDecision.waiting)
    }

    /// FYI: what only tells, below Your turn, outside its number and every
    /// badge. Seen clears one.
    var fyi: [PendingDecision] {
        visibleBoard?.fyi ?? hosts.flatMap(PendingDecision.fyi).filter { !seenHeld.contains($0.id) }
    }

    /// External participants' items waiting on every host: a count only.
    /// This app never receives those cards; they are decided on the web or
    /// Mac.
    var externalWaiting: Int {
        if let board = visibleBoard { return board.decisionHosts.reduce(0) { $0 + $1.externalWaiting } }
        return hosts.reduce(0) { $0 + $1.externalWaiting }
    }

    /// FYI's number: tendd's on the board, else what is listed.
    var fyiCount: Int { visibleBoard?.fyiCount ?? fyi.count }

    /// Your turn's Can't be answered group: questions whose asker is gone,
    /// not in Your turn and not counted on the badge.
    var cantAnswer: [PendingDecision] {
        visibleBoard?.cantAnswer ?? hosts.flatMap(PendingDecision.from).filter { $0.unanswerable != nil }
    }

    /// The group's count: per host, its exact count but never less than
    /// it lists.
    var cantAnswerCount: Int {
        if let board = visibleBoard { return board.cantAnswerCount }
        return DeviceHome.cantAnswerFloor(
            listed: cantAnswer.map(\.host),
            exact: hosts.map { ($0.alias, $0.queue.unanswerableCount) }
        )
    }

    /// Keep and Close all act on the host that holds the question, the
    /// paired one or a Fleet host whose section says it takes them
    /// (docs/proposals/FLEET_UNANSWERABLE.md).
    func canKeep(_ decision: PendingDecision) -> Bool {
        decision.decidable && flags(decision.host).keep
    }

    /// One Close all per host, each with exactly its listed questions:
    /// the paired host first, then the others by name. Empty where a
    /// host's switch is off.
    var closable: [CloseAllGroup] {
        let listed = cantAnswer.filter { $0.decidable && flags($0.host).close }
        let hosts = Dictionary(grouping: listed, by: \.host)
        return hosts.map { CloseAllGroup(host: $0.key, local: $0.value.first?.hostIsLocal ?? false, decisions: $0.value) }
            .sorted { ($0.local ? 0 : 1, $0.host) < ($1.local ? 0 : 1, $1.host) }
    }

    /// Another host's folded questions that cannot be kept or closed from
    /// here, and why.
    var cantAnswerNotes: [CantAnswerNote] {
        let remote = Set(cantAnswer.filter { !$0.hostIsLocal }.map(\.host))
        return remote.sorted().compactMap { host in
            let f = flags(host)
            let reason: CantAnswerNote.Reason? = if !f.control {
                .observeOnly
            } else if !f.keep {
                .upgrade
            } else if !f.close {
                .closeOff
            } else {
                nil
            }
            return reason.map { CantAnswerNote(host: host, reason: $0) }
        }
    }

    private func flags(_ host: String) -> (keep: Bool, close: Bool, control: Bool) {
        if let board = visibleBoard {
            let section = board.decisionHosts.first { $0.alias == host }
            return (section?.subjectCheck ?? false, section?.closeUnanswerable ?? false, section?.control ?? false)
        }
        let section = hosts.first { $0.alias == host }
        return (section?.subjectCheck ?? false, section?.closeUnanswerable ?? false, section?.control ?? false)
    }

    /// What the last Close all did, in words, until dismissed. It belongs
    /// to the pairing it was made under: a new session clears it.
    private(set) var closeAllResult: (ok: Bool, text: String)?

    func dismissCloseAllResult() { closeAllResult = nil }

    /// "Nothing needs you" only when every host was read in full, every
    /// entry decoded, and none is waiting: an item this app cannot read, a
    /// cut-off list or a host that could not be read is never all clear.
    static func allClear(_ hosts: [HostQueue]) -> Bool {
        // No host in the answer: nothing was read, so nothing is known.
        guard !hosts.isEmpty else { return false }
        // Questions nobody can answer wait in their own group, not here;
        // what only tells waits under FYI.
        return hosts.allSatisfy { section in
            section.queue.isComplete && section.unavailable.isEmpty
                && section.queue.items.allSatisfy { item in
                    if case .humanRequest(let entry) = item {
                        return entry.unanswerable != nil || section.fyiRequests.contains(entry.requestID)
                    }
                    return false
                }
        }
    }

    /// Of Your turn, what can be decided from here (COUNTS.md
    /// `actionable`). Not the badge: the badge is Your turn's number.
    var actionableCount: Int {
        visibleBoard?.counts?.actionable ?? pending.filter(\.decidable).count
    }

    /// The Home tab's and the iPad sidebar's badge: Your turn's number.
    var badgeCount: Int { count(.yourTurn) }

    /// The device icon matches the full queue total sent by APNs.
    var iconBadgeCount: Int { visibleBoard?.count(.yourTurn) ?? pending.count }

    var badgeLabel: String? {
        if yourTurnMayBeMore { return "\(badgeCount)+" }
        return badgeCount > 0 ? "\(badgeCount)" : nil
    }

    /// Whether more may need the person than Your turn's number says: a
    /// queue that was not read whole.
    var yourTurnMayBeMore: Bool {
        if let board = visibleBoard { return board.yourTurnMayBeMore }
        // An answer with no host covers nothing: unknown, so partial.
        return loaded && (hosts.isEmpty || !hosts.allSatisfy { $0.unavailable.isEmpty && $0.queue.isComplete })
    }

    private static func past(_ history: [HostHistory]) -> [PastDecision] {
        history
            .flatMap { section in section.history.items.map { PastDecision(item: $0, host: section.alias, hostIsLocal: section.local, hostCanFinish: section.canFinishTasks) } }
            .sorted { ($0.at ?? .distantPast) > ($1.at ?? .distantPast) }
    }

    // MARK: Pairing

    func startPairing(address: String, name: String, scope wanted: DeviceScope = .decide) {
        pairingProblem = nil
        pairingTimedOut = false
        pairingWorkStart = nil
        let origin: ServerOrigin
        do {
            origin = try ServerOrigin(parsing: address)
        } catch {
            pairingProblem = error.localizedDescription
            return
        }
        let deviceName = name.trimmingCharacters(in: .whitespacesAndNewlines).nonEmpty ?? UIDevice.current.name
        let platform = UIDevice.current.userInterfaceIdiom == .pad ? "ipados" : "ios"
        pairingTask?.cancel()
        checkingPairing = true
        let mine = UUID()
        attempt = mine
        pairingTask = Task { [weak self] in
            let client = DashboardClient(origin: origin)
            // Only the latest, uncancelled attempt may touch state.
            @MainActor func current() -> AppModel? {
                guard let self, self.attempt == mine, !Task.isCancelled else { return nil }
                return self
            }
            do {
                let request = try await client.requestPairing(name: deviceName, platform: platform, scope: wanted)
                guard let model = current() else { return }
                let expires = Date().addingTimeInterval(TimeInterval(request.expiresIn))
                model.checkingPairing = false
                model.pairingRequestedScope = wanted
                model.pairingWorkStart = request.workStart
                model.phase = .waitingForApproval(origin: origin, userCode: request.userCode, expires: expires)
                let interval = UInt64(max(request.interval, 1))
                while Date() < expires {
                    try await Task.sleep(nanoseconds: interval * 1_000_000_000)
                    let answer = try await client.pollPairing(deviceCode: request.deviceCode)
                    guard let model = current() else { return }
                    if case .issued(let device, let token, let scope) = answer {
                        model.paired(Pairing(origin: origin, device: device, token: token, scope: scope))
                        model.scopeNote = wanted == .operate && scope == .decide ? .grantedLess : nil
                        await model.refreshDevice()
                        await model.refresh()
                        return
                    }
                }
                current()?.fail(String(localized: "The code expired before it was approved. Start again."))
            } catch is CancellationError {
                return
            } catch {
                switch error {
                case DashboardError.transport(let detail), DashboardError.timedOut(let detail):
                    current()?.fail(
                        String(localized: "Could not reach the dashboard at \(origin.display). Check that your phone can reach this HTTPS address. \(detail)"),
                        timedOut: error as? DashboardError == .timedOut(detail)
                    )
                default:
                    current()?.fail(error.localizedDescription)
                }
            }
        }
    }

    private func paired(_ pairing: Pairing) {
        guard install(pairing) else {
            fail(String(localized: "Could not keep the key in this device's Keychain."))
            return
        }
    }

    /// Keep a new key and use it from now on; false, changing nothing, when
    /// the Keychain would not take it.
    private func install(_ pairing: Pairing) -> Bool {
        guard CredentialStore.save(pairing) else { return false }
        attempt = UUID()
        session = UUID()
        hostPushRegistration = nil
        signOutProblem = nil
        upgrade = nil
        upgradeProblem = nil
        scope = pairing.scope
        phase = .paired(pairing)
        return true
    }

    private func fail(_ message: String, timedOut: Bool = false) {
        attempt = UUID()
        checkingPairing = false
        pairingProblem = message
        pairingTimedOut = timedOut
        phase = .unpaired
    }

    func cancelPairing() {
        attempt = UUID()
        pairingTask?.cancel()
        pairingTask = nil
        checkingPairing = false
        phase = .unpaired
    }

    /// Ask the dashboard for hosts and new work as a new device, keeping
    /// this decide key until the new one is issued. Then the new key
    /// replaces it here, and the old one is removed on the dashboard.
    func requestHostsAndWork() {
        guard let old = pairing, !operates, upgrade == nil, !signingOut else { return }
        upgradeProblem = nil
        let platform = UIDevice.current.userInterfaceIdiom == .pad ? "ipados" : "ios"
        pairingTask?.cancel()
        let mine = UUID()
        attempt = mine
        pairingTask = Task { [weak self] in
            let client = DashboardClient(origin: old.origin)
            // Only the latest attempt, on the key it started from, counts.
            @MainActor func current() -> AppModel? {
                guard let self, self.attempt == mine, !Task.isCancelled,
                      self.pairing?.token == old.token else { return nil }
                return self
            }
            do {
                let request = try await client.requestPairing(name: old.device.name, platform: platform, scope: .operate)
                guard let model = current() else { return }
                let expires = Date().addingTimeInterval(TimeInterval(request.expiresIn))
                model.upgrade = Upgrade(origin: old.origin, userCode: request.userCode, expires: expires)
                let interval = UInt64(max(request.interval, 1))
                while Date() < expires {
                    try await Task.sleep(nanoseconds: interval * 1_000_000_000)
                    let answer = try await client.pollPairing(deviceCode: request.deviceCode)
                    guard let model = current() else { return }
                    if case .issued(let device, let token, let scope) = answer {
                        guard model.install(Pairing(origin: old.origin, device: device, token: token, scope: scope)) else {
                            // The old key stays, here and on the dashboard;
                            // the new one, never kept, is given back.
                            model.failUpgrade(String(localized: "Could not keep the new key in this device's Keychain. This device still decides with its current key; ask again."))
                            try? await DashboardClient(origin: old.origin, token: token).forget()
                            return
                        }
                        model.scopeNote = scope == .decide ? .grantedLess : nil
                        // The old key is not needed any more; if the
                        // dashboard cannot be told, it expires unused.
                        do {
                            try await DashboardClient(origin: old.origin, token: old.token).forget()
                        } catch {
                            model.outcome = String(localized: "The previous key could not be removed on the dashboard. Remove \"\(old.device.name)\" under access ▸ Devices, or let it expire.")
                        }
                        await model.refreshDevice()
                        await model.refresh()
                        return
                    }
                }
                current()?.failUpgrade(String(localized: "The code expired before it was approved. This device still decides; ask again."))
            } catch is CancellationError {
                return
            } catch {
                current()?.failUpgrade(error.localizedDescription)
            }
        }
    }

    func cancelUpgrade() {
        attempt = UUID()
        pairingTask?.cancel()
        pairingTask = nil
        upgrade = nil
    }

    private func failUpgrade(_ message: String) {
        attempt = UUID()
        upgrade = nil
        upgradeProblem = message
    }

    /// Unpair on the dashboard, then forget the key here. When the
    /// dashboard cannot be reached the key is kept and the failure shown,
    /// so revoking can be retried; `forgetLocally` is the explicit way out.
    func signOut() async {
        guard let client, !signingOut else { return }
        // An upgrade answered while the dashboard forgets this key must not
        // install a new one: stop it before anything is awaited.
        cancelUpgrade()
        signingOut = true
        defer { signingOut = false }
        let mine = session
        // Best effort: the host also drops it with the device.
        if pairing?.push != nil {
            _ = beginPushWrite()
            try? await client.removePush()
            // Whatever overlapped it, the host may hold nothing now.
            hostPushRegistration = nil
            pushWritesInFlight -= 1
        }
        do {
            try await client.forget()
        } catch DashboardError.signedOut {
            // Already unpaired there: nothing left to revoke.
        } catch {
            guard session == mine else { return }
            signOutProblem = String(localized: "The dashboard could not be reached, so this device is still paired there: \(error.localizedDescription)")
            return
        }
        guard session == mine else { return }
        forgetLocally()
    }

    /// Forget the key on this device only. The dashboard still lists the
    /// device until it is removed under access ▸ Devices or expires.
    func forgetLocally() {
        CredentialStore.clear()
        cancelUpgrade()
        upgradeProblem = nil
        scopeNote = nil
        pushSupport = nil
        pushProblem = nil
        hostPushRegistration = nil
        pushFocus = nil
        focusedDecision = nil
        session = UUID()
        signOutProblem = nil
        phase = .unpaired
        hosts = []
        history = []
        fleet = nil
        board = nil
        heldMarks = [:]
        seenHeld = []
        fleetProblem = nil
        features = []
        submitsDecisions = false
        submissions = [:]
        // What this device kept goes with the pairing.
        KeptDecisionStore.clear()
        kept = []
        keptScope = nil
        keptChecked = nil
        keptNotices = []
        restoredDrafts = [:]
        scope = .decide
        loaded = false
        historyLoaded = false
        problem = nil
        failures = [:]
        fenceEvidence()
        outcome = nil
        closeAllResult = nil
    }

    /// The user-facing message for a failed call made under `mine`; a 401
    /// means this device was removed, so it is unpaired here too.
    private func handle(_ error: Error, session mine: UUID) -> String {
        if case DashboardError.signedOut = error, session == mine {
            forgetLocally()
            pairingProblem = DashboardError.signedOut.localizedDescription
        }
        return error.localizedDescription
    }

    // MARK: Reading

    /// A refresh asked for while one was running: run once more after it,
    /// so a decision never leaves a stale card behind.
    private var refreshAgain = false
    /// Callers whose refresh was folded into the running one, each with the
    /// round that serves it: the next one to start after it asked.
    private var refreshWaiters: [(round: Int, waiter: CheckedContinuation<Bool, Never>)] = []
    /// Rounds of reading started so far.
    private var refreshRounds = 0

    /// Read the board. When a refresh is already running, this one is
    /// served by its next round and returns once that round is done. If
    /// the running refresh stops before then (signed out and paired again,
    /// its task cancelled), a waiting caller takes over and reads itself.
    func refresh() async {
        if refreshing {
            refreshAgain = true
            let served = await withCheckedContinuation { refreshWaiters.append((refreshRounds + 1, $0)) }
            if served { return }
            // Handed over: `refreshing` stays set for the others waiting.
        } else {
            refreshing = true
        }
        defer { endRefresh() }
        repeat {
            refreshAgain = false
            guard let client else { return }
            refreshRounds += 1
            let round = refreshRounds
            guard await refreshRound(client) else { return }
            serveRefreshWaiters(through: round)
        } while refreshAgain
    }

    /// Return the callers that `round` served.
    private func serveRefreshWaiters(through round: Int) {
        let served = refreshWaiters.filter { $0.round <= round }
        refreshWaiters.removeAll { $0.round <= round }
        served.forEach { $0.waiter.resume(returning: true) }
    }

    /// The running refresh stopped: hand the rest to a caller still
    /// waiting, or stop.
    private func endRefresh() {
        guard !refreshWaiters.isEmpty else {
            refreshing = false
            return
        }
        refreshWaiters.removeFirst().waiter.resume(returning: false)
    }

    /// One read of what Home shows; false when it stopped before an answer
    /// for this pairing (signed out or paired again, or cancelled).
    private func refreshRound(_ client: DashboardClient) async -> Bool {
        let mine = session
        async let fleetRead: Void = refreshFleet(client, session: mine)
        if readsBoard {
            await refreshBoard(client, session: mine)
            // Still on the board (not narrowed while reading): done.
            if readsBoard {
                await fleetRead
                return session == mine && !Task.isCancelled
            }
        }
        if readsDecisionBoard {
            await refreshBoard(client, session: mine, decideOnly: true)
            await fleetRead
            return session == mine && !Task.isCancelled
        }
        do {
            let read = try await client.queue()
            guard session == mine else { await fleetRead; return false }
            // @Observable notifies on every write: an unchanged tick writes
            // nothing, so Home does not re-render every 10 s.
            if hosts != read { hosts = read }
            let listed = Set(read.flatMap(PendingDecision.fyi).map(\.id))
            let seen = seenHeld.intersection(listed)
            if seen != seenHeld { seenHeld = seen }
            pruneEvidence(read.map { ($0.alias, $0.local, $0.control) })
            if !loaded {
                loaded = true
                LaunchTimings.shared.mark("ready")
            }
            if problem != nil { problem = nil }
        } catch is CancellationError {
            await fleetRead
            return false
        } catch {
            guard session == mine else { await fleetRead; return false }
            let message = handle(error, session: mine)
            if problem != message { problem = message }
        }
        await fleetRead
        return session == mine && !Task.isCancelled
    }

    /// Read the hosts when this device may. A 403 means the dashboard
    /// narrowed it to deciding: say so and stop asking.
    private func refreshFleet(_ client: DashboardClient, session mine: UUID) async {
        guard scope == .operate else { return }
        let generation = capability
        do {
            let read = try await client.fleet()
            // Narrowed while this was in flight: the answer is no longer ours.
            guard session == mine, capability == generation, scope == .operate else { return }
            if fleet != read { fleet = read }
            if fleetProblem != nil { fleetProblem = nil }
        } catch DashboardError.notAllowed {
            guard session == mine else { return }
            narrow()
        } catch is CancellationError {
            return
        } catch {
            guard session == mine else { return }
            let message = handle(error, session: mine)
            if fleetProblem != message { fleetProblem = message }
        }
    }

    /// Read Home's board. Your turn comes from it too, so a failure is
    /// shown like a failed queue read; the last good board stays.
    private func refreshBoard(_ client: DashboardClient, session mine: UUID, decideOnly: Bool = false) async {
        let generation = capability
        do {
            let read = try await (decideOnly ? client.decisionBoard() : client.home())
            guard session == mine, capability == generation, decideOnly ? readsDecisionBoard : readsBoard else { return }
            let held = heldMarks.filter { read.awaitsMark(id: $0.key, key: $0.value) }
            if held != heldMarks { heldMarks = held }
            let listed = Set(read.fyi.map(\.id))
            let seen = seenHeld.intersection(listed)
            if seen != seenHeld { seenHeld = seen }
            if board != read { board = read }
            pruneEvidence(read.decisionHosts.map { ($0.alias, $0.local, $0.control) })
            if !loaded {
                loaded = true
                LaunchTimings.shared.mark("ready")
            }
            if !boardIsCurrent { boardIsCurrent = true }
            if problem != nil { problem = nil }
        } catch DashboardError.notAllowed {
            guard session == mine else { return }
            if boardIsCurrent { boardIsCurrent = false }
            narrow()
        } catch is CancellationError {
            return
        } catch {
            guard session == mine else { return }
            if boardIsCurrent { boardIsCurrent = false }
            let message = handle(error, session: mine)
            if problem != message { problem = message }
        }
    }

    /// Home stops reading the board: the queue it skipped is unknown, so
    /// Your turn waits for it instead of showing an empty queue as clear.
    private func leaveBoard() {
        board = nil
        heldMarks = [:]
        seenHeld = []
        hosts = []
        loaded = false
        refreshAgain = refreshing
    }

    /// The dashboard limited this device to deciding.
    private func narrow() {
        if readsBoard { leaveBoard() }
        capability = UUID()
        scope = .decide
        scopeNote = .limited
        features = []
        fleet = nil
        board = nil
        heldMarks = [:]
        seenHeld = []
        fleetProblem = DashboardError.notAllowed.localizedDescription
        if var pairing {
            pairing.scope = .decide
            if CredentialStore.save(pairing) { phase = .paired(pairing) }
        }
    }

    // MARK: Lanes

    /// The hosts, only while this device may see them.
    var visibleFleet: FleetSnapshot? { operates ? fleet : nil }
    var inProgress: [LaneAgent] { visibleFleet.map(FleetLanes.inProgress) ?? [] }
    var finishedAgents: [LaneAgent] { visibleFleet.map { FleetLanes.finished($0) } ?? [] }
    /// Finished's one Earlier row without tendd's board: idle agents
    /// whose last turn is over a day old, newest first.
    var earlierFinishedAgents: [LaneAgent] {
        visibleFleet.map { FleetLanes.earlier($0) } ?? []
    }

    /// Home's optional launch lanes, followed by the live board.
    var lanes: [Lane] {
        var result: [Lane] = []
        if visibleBoard?.backlog.isEmpty == false { result.append(.backlog) }
        if visibleBoard?.scheduled.isEmpty == false { result.append(.scheduled) }
        return result + Lane.board
    }

    /// Decisions taken within the Finished window.
    var recentPast: [PastDecision] {
        let now = Date()
        return past.filter { $0.at.map { now.timeIntervalSince($0) <= FleetLanes.finishedWindow } ?? false }
    }

    /// A lane's number (apps/shared/Design/COUNTS.md): tendd's counts as
    /// given, or the same rules applied to what this app read. Decided
    /// history is never counted: it has its own heading.
    func count(_ lane: Lane) -> Int {
        if let board = visibleBoard {
            if lane == .yourTurn, yourTurnShowsMine { return board.mineCount }
            return board.count(lane)
        }
        switch lane {
        case .backlog, .scheduled: return 0
        case .yourTurn: return pending.count
        case .inProgress: return inProgress.count
        case .finished: return finishedAgents.count
        }
    }

    // MARK: Agents and work

    /// The Fleet record of an agent a unit names, to open its detail.
    func laneAgent(_ ref: BoardAgent) -> LaneAgent? {
        guard let session = ref.sessionID,
              let host = visibleFleet?.hosts.first(where: { $0.alias == ref.host }),
              let agent = host.agents.first(where: { $0.sessionID == session })
        else { return nil }
        return LaneAgent(agent: agent, host: host.alias, hostIsLocal: host.local)
    }

    func capture(_ agent: LaneAgent) async throws -> String {
        guard let client, !agent.agent.sessionID.isEmpty else { return "" }
        guard canCapture else { throw DashboardError.notAllowed }
        let mine = session
        do {
            return try await client.capture(host: agent.host, sessionID: agent.agent.sessionID)
        } catch DashboardError.notAllowed {
            if session == mine { narrow() }
            throw DashboardError.notAllowed
        } catch {
            _ = handle(error, session: mine)
            throw error
        }
    }

    func workOptions(host: String, find: String = "") async throws -> WorkOptions {
        guard let client else { throw DashboardError.signedOut }
        guard canStartWork else { throw DashboardError.notAllowed }
        return try await client.workOptions(host: host, find: find)
    }

    func taskPreview(_ request: StartWorkRequest) async throws -> TaskPreview {
        guard let client else { throw DashboardError.signedOut }
        guard canStartWork else { throw DashboardError.notAllowed }
        return try await client.taskPreview(request)
    }

    /// Start new work. The caller has already asked for Face ID. The answer
    /// says whether it started, failed, or may have started (unknown).
    func startWork(_ request: StartWorkRequest, retry: Bool = false) async throws -> StartedWork {
        guard let client else { throw DashboardError.signedOut }
        guard canStartWork else { throw DashboardError.notAllowed }
        let mine = session
        do {
            let started = try await client.startWork(request, retry: retry)
            guard session == mine else { return started }
            outcome = switch started.state {
            case "started": started.task?.needsYou == true
                ? String(localized: "The agent is waiting for you.") : String(localized: "Started.")
            case "unknown", "reserved": String(localized: "It may have started; check the host.")
            default: String(localized: "Not started.")
            }
            await refresh()
            return started
        } catch DashboardError.notAllowed {
            if session == mine { narrow() }
            throw DashboardError.notAllowed
        } catch {
            _ = handle(error, session: mine)
            throw error
        }
    }

    func refreshHistory() async {
        guard let client else { return }
        let mine = session
        do {
            let read = try await client.history()
            guard session == mine else { return }
            if history != read { history = read }
            if !historyLoaded { historyLoaded = true }
            if !historyIsCurrent { historyIsCurrent = true }
        } catch is CancellationError {
            return
        } catch {
            guard session == mine else { return }
            if historyIsCurrent { historyIsCurrent = false }
            let message = handle(error, session: mine)
            if problem != message { problem = message }
        }
    }

    // MARK: A result's changes

    /// Where a result's changes are kept: its host and review id; nil for
    /// anything but a result.
    static func evidenceKey(_ decision: PendingDecision) -> String? {
        if case .result(let item) = decision.kind { return "\(decision.host)\n\(item.id)" }
        return nil
    }

    /// The entry a view shows for a result; nil for anything else.
    func evidenceEntry(_ decision: PendingDecision) -> EvidenceEntry? {
        guard let key = Self.evidenceKey(decision) else { return nil }
        if let entry = evidenceEntries[key] { return entry }
        let entry = EvidenceEntry(host: decision.host, local: decision.hostIsLocal)
        evidenceEntries[key] = entry
        return entry
    }

    /// Whether this host's diffs may be read from here: this host, or
    /// another one the current board or queue lists in control mode. A
    /// host in observe mode, or one not listed, is not read.
    func evidenceAllowed(_ decision: PendingDecision) -> Bool {
        decision.hostIsLocal || controls(decision.host)
    }

    /// The current roster lists this host with `control` on.
    private func controls(_ alias: String) -> Bool {
        if let board = visibleBoard {
            return board.decisionHosts.contains { $0.alias == alias && $0.control }
        }
        return hosts.contains { $0.alias == alias && $0.control }
    }

    /// Forget every read, and let none in flight land: the device's access
    /// changed (sign-out, a new pairing, a narrower scope).
    private func fenceEvidence() {
        for entry in evidenceEntries.values { entry.reset() }
    }

    /// After a successful read of the board or the queue: another host
    /// that is gone from it or no longer in control mode loses its diffs,
    /// shown or not, and its reads in flight. A failed read says nothing.
    private func pruneEvidence(_ roster: [(alias: String, local: Bool, control: Bool)]) {
        let readable = Set(roster.filter { $0.local || $0.control }.map(\.alias))
        for entry in evidenceEntries.values where !entry.local && !readable.contains(entry.host) {
            entry.reset()
        }
    }

    /// Read what a result changed, once: a read in flight or done is not
    /// repeated; a failed one, or one the host could not serve just now
    /// (busy, timed out, unreachable), only when asked to (`retry`). The
    /// read belongs to this model, not to the view that asked: leaving the
    /// screen never cancels it. Returns the read, for tests to await.
    @discardableResult
    func loadEvidence(_ decision: PendingDecision, retry: Bool = false) -> Task<Void, Never>? {
        guard case .result(let item) = decision.kind, let entry = evidenceEntry(decision), let client else { return nil }
        guard evidenceAllowed(decision) else {
            entry.reset()
            return nil
        }
        switch entry.phase {
        case .loading?: return nil
        case .read?, .failed?: if !(retry && entry.retryable) { return nil }
        case nil: break
        }
        let token = UUID()
        entry.token = token
        entry.phase = .loading
        let mine = session
        let host = decision.hostIsLocal ? nil : decision.host
        return Task { @MainActor [weak self] in
            let next: EvidenceEntry.Phase
            var failure: Error?
            do {
                next = .read(try await client.reviewEvidence(id: item.id, host: host))
            } catch {
                failure = error
                next = .failed(error.localizedDescription)
            }
            // Access changed, the read was replaced, or the host left
            // control while it was read: nothing that came back lands, not
            // even a 401's sign-out.
            guard let self, self.session == mine, entry.token == token else { return }
            entry.token = nil
            guard self.evidenceAllowed(decision) else {
                entry.phase = nil
                return
            }
            if let failure, !(failure is CancellationError) {
                let message = self.handle(failure, session: mine)
                // A 401 signed this device out: the fence cleared it.
                guard self.session == mine else { return }
                entry.phase = .failed(message)
            } else {
                entry.phase = next
            }
        }
    }

    // MARK: Deciding

    /// The key for this card's decision: the one already used for exactly
    /// `sent`, else a new one. An edited answer is a new submission.
    private func submissionKey(_ decision: PendingDecision, _ sent: String) -> String? {
        guard submitsDecisions else { return nil }
        if let held = submissions[decision.id], held.sent == sent { return held.key }
        let key = UUID().uuidString.lowercased()
        submissions[decision.id] = (sent, key)
        return key
    }

    /// Whether a failure leaves the decision unknown: no answer, a 5xx, or
    /// still being recorded. Retried with the same submission.
    static func unconfirmed(_ error: Error) -> Bool {
        switch error {
        case DashboardError.transport, DashboardError.timedOut: true
        case DashboardError.server(let status, _): status >= 500
        default: false
        }
    }

    /// Send one decision. With a submission key, an unconfirmed failure is
    /// retried a few times under the same key; the host reads what is
    /// recorded before writing, so the asker never gets it twice.
    private func act(_ decision: PendingDecision, done: String, sent: String?, keeping: ((String) -> KeptDecision)? = nil, _ call: @escaping (DashboardClient, String?) async throws -> Void) async -> Bool {
        // One decision in flight per card, a recovered Send again included.
        guard let client, !busy.contains(decision.id) else { return false }
        let mine = session
        busy.insert(decision.id)
        defer { busy.remove(decision.id) }
        // A decision made on the card supersedes what a relaunch recovered.
        keptNotices.removeAll { $0.id == decision.id }
        let key = sent.flatMap { submissionKey(decision, $0) }
        // Saved before it is sent: a relaunch reads it back by its key.
        if let key, let keeping { keep(decision.id, keeping(key)) }
        defer {
            if session == mine, let key, submissions[decision.id]?.key != key { keep(decision.id, nil, submission: key) }
        }
        do {
            var attempt = 0
            while true {
                do {
                    try await call(client, key)
                    break
                } catch where !decision.isRemoteStart && key != nil && Self.unconfirmed(error) && attempt < Self.decisionRetryDelays.count {
                    try? await Task.sleep(nanoseconds: Self.decisionRetryDelays[attempt])
                    attempt += 1
                    guard session == mine else { return false }
                }
            }
            guard session == mine else { return false }
            failures[decision.id] = nil
            submissions[decision.id] = nil
            outcome = key == nil || decision.isRemoteStart ? done : "\(done) \(String(localized: "Recorded."))"
            await refresh()
            await refreshHistory()
            return true
        } catch DashboardError.decided(let receipt) {
            guard session == mine else { return false }
            // Settled without this decision: a new one gets a new key.
            submissions[decision.id] = nil
            failures[decision.id] = receipt.text
            await refresh()
            return false
        } catch {
            guard session == mine else { return false }
            if key != nil, Self.unconfirmed(error) {
                if decision.isRemoteStart, let key, let keeping {
                    settleKept(keeping(key), nil)
                    return false
                }
                // Not known to be recorded: the draft and the key stay.
                failures[decision.id] = DecisionReceipt.stillPending
                return false
            }
            submissions[decision.id] = nil
            failures[decision.id] = handle(error, session: mine)
            return false
        }
    }

    func resolvePermission(_ approval: TendProviderApproval, choice: TendProviderApproval.Choice) async {
        guard let client, choice == .deny || operates, !busy.contains(approval.id) else { return }
        let mine = session
        busy.insert(approval.id)
        defer { busy.remove(approval.id) }
        do {
            try await client.resolvePermission(approval, choice: choice)
            guard session == mine else { return }
            failures[approval.id] = nil
            outcome = String(localized: "Sent to the agent.")
            await refresh()
        } catch {
            guard session == mine else { return }
            failures[approval.id] = handle(error, session: mine)
        }
    }

    /// Whether an approval card is approved or declined from here: its
    /// host takes it (`PendingDecision.approvesHere`), and on another host
    /// the decision is keyed to the generation read, as the attested path
    /// requires.
    func approves(_ decision: PendingDecision) -> Bool {
        guard decision.isApproval, decision.decidable, decision.approvesHere else { return false }
        guard !decision.hostIsLocal else { return true }
        guard case .question(let entry) = decision.kind else { return false }
        return submitsDecisions && entry.generation != nil
    }

    /// Answer a question. An approval card takes only Approve or Decline
    /// (`approved: true`, or `declined`), sent as `approval`; a typed answer
    /// to one is never sent as an approval.
    func answer(_ decision: PendingDecision, text: String, declined: Bool = false, approved: Bool = false) async -> Bool {
        guard case .question(let entry) = decision.kind else { return false }
        if decision.isRemoteStart {
            guard operates, decision.decidable, submitsDecisions, entry.generation != nil,
                  !recoveryNeedsCheck(decision.id), !declined, text == "Retry" || text == "Discard" else { return false }
        }
        let approval: String?
        if decision.isApproval {
            guard approves(decision), approved != declined else { return false }
            approval = approved ? "approved" : "declined"
        } else {
            guard !approved else { return false }
            approval = nil
        }
        let host = decision.hostIsLocal ? nil : decision.host
        let generation = submitsDecisions ? entry.generation : nil
        let sent = "answer\u{0}\(declined)\u{0}\(generation.map(String.init) ?? "")\u{0}\(text)" + (approval.map { "\u{0}approval=\($0)" } ?? "")
        let keeping = { (key: String) in
            KeptDecision(card: decision.id, kind: .request, item: entry.requestID, host: host, hostNode: decision.hostNode, submission: key, generation: generation, sent: sent, title: decision.title, answer: text, declined: declined, approval: approval, startRecovery: decision.isRemoteStart ? true : nil, at: Date())
        }
        let done = if decision.isRemoteStart {
            String(localized: "Recovery request recorded on \(decision.host).")
        } else if approved {
            String(localized: "Approved.")
        } else {
            declined ? String(localized: "Declined.") : String(localized: "Answered.")
        }
        return await act(decision, done: done, sent: sent, keeping: keeping) {
            _ = try await $0.answer(requestID: entry.requestID, answer: text, declined: declined, approval: approval, host: host, submission: $1, generation: generation)
        }
    }

    /// Seen on an FYI: tendd records who saw it and completes it, with no
    /// wake. On success its row goes at once and the board is read again;
    /// a refusal (a decision now, already answered, a host that cannot
    /// take it) is said on the row. Opening it never does this.
    func seen(_ decision: PendingDecision) async -> Bool {
        guard decision.fyi, let requestID = decision.requestID else { return false }
        let host = decision.hostIsLocal ? nil : decision.host
        guard let client else { return false }
        let mine = session
        busy.insert(decision.id)
        defer { busy.remove(decision.id) }
        do {
            try await client.seen(requestID: requestID, host: host)
            guard session == mine else { return false }
            failures[decision.id] = nil
            seenHeld.insert(decision.id)
            outcome = String(localized: "Seen.")
            await refresh()
            await refreshHistory()
            return true
        } catch {
            guard session == mine else { return false }
            failures[decision.id] = handle(error, session: mine)
            return false
        }
    }

    // MARK: Looks Good

    /// Looks Good is offered on a finished unit not yet set aside, with
    /// the key of the result shown, on a device that reads the board.
    func canMarkReviewed(_ unit: BoardUnit) -> Bool {
        readsBoard && unit.lane == .finished && !unit.reviewed && unit.reviewKey != nil
    }

    /// The unit a detail opened from `snapshot` may mark: the one the
    /// board lists now, finished with the same review key, not yet set
    /// aside. nil once it left the board, changed or was marked.
    func liveReviewable(_ snapshot: BoardUnit) -> BoardUnit? {
        guard let board = visibleBoard else { return nil }
        for case .unit(let live) in board.items(.finished) where live.id == snapshot.id {
            return live.reviewKey == snapshot.reviewKey && canMarkReviewed(live) ? live : nil
        }
        return nil
    }

    /// The busy and failure key of a unit's Looks Good.
    static func reviewSlot(_ unit: BoardUnit) -> String { "unit/" + unit.id }

    /// Looks Good: set this result aside until it changes again. On
    /// success the mark is held here and the board read again: the unit
    /// folds under "Show N reviewed" even if that read fails. When it
    /// changed since it was shown (409) or left the board (404, it went
    /// back to work), that is said and the board is read again; on any
    /// failure nothing is marked.
    func markReviewed(_ unit: BoardUnit) async -> Bool {
        guard canMarkReviewed(unit), let key = unit.reviewKey, let client else { return false }
        let slot = Self.reviewSlot(unit)
        guard !busy.contains(slot) else { return false }
        let mine = session
        busy.insert(slot)
        failures[slot] = nil
        defer { busy.remove(slot) }
        do {
            try await client.markReviewed(id: unit.id, reviewKey: key)
            guard session == mine, readsBoard else { return false }
            heldMarks[unit.id] = key
            await refresh()
            return true
        } catch {
            guard session == mine else { return false }
            let message = handle(error, session: mine)
            guard session == mine else { return false }
            failures[slot] = message
            switch error {
            case DashboardError.resultChanged, DashboardError.server(404, _): await refresh()
            default: break
            }
            return false
        }
    }

    func setOutside(_ card: TendOutsideCard, recheck: Date?, note: String) async throws {
        guard let client else { throw DashboardError.signedOut }
        let started = session
        try await client.setOutside(card, recheck: recheck, note: note)
        if session == started { await refresh() }
    }

    func refreshTriage(_ action: TurnTriageAction) async throws -> [TurnTriageTarget] {
        guard let client else { throw DashboardError.signedOut }
        let started = session
        let generation = capability
        let current = try await (operates ? client.home() : client.decisionBoard())
        guard started == session, generation == capability else { throw DashboardError.signedOut }
        return (current.items(.yourTurn) + current.older).compactMap(\.triageRow)
            .filter { action.allows(canWait: $0.canWait) }.map(\.target)
    }

    func triage(_ cards: [TurnTriageTarget], action: TurnTriageAction) async throws -> [TurnTriageReceipt] {
        guard let client else { throw DashboardError.signedOut }
        let started = session
        let scope = capability
        let receipts = try await client.triage(cards, action: action)
        guard started == session, scope == capability else { throw DashboardError.signedOut }
        await refresh()
        guard started == session, scope == capability else { throw DashboardError.signedOut }
        return receipts
    }

    func older(_ request: TendOlderRequest) async throws -> TendOlderOutcome {
        guard let client else { throw DashboardError.signedOut }
        let started = session
        let allowed = capability
        do {
            let result = try await client.older(request)
            guard started == session, allowed == capability else { throw DashboardError.signedOut }
            if case .confirm = request { await refresh() }
            guard started == session, allowed == capability else { throw DashboardError.signedOut }
            return result
        } catch {
            if started == session, allowed == capability { _ = handle(error, session: started) }
            throw error
        }
    }

    /// Later's presentation owns its progress and error so scrolling Home
    /// does not subscribe every card to another action's state.
    func setLater(_ card: LaterCard, choice: String?) async -> String? {
        guard let client else { return nil }
        let mine = session
        do {
            try await client.setLater(card, choice: choice)
            if session == mine { await refresh() }
            return nil
        } catch {
            guard session == mine else { return nil }
            let message = handle(error, session: mine)
            if session == mine { await refresh() }
            return message
        }
    }

    /// Keep: back in Your turn until its asker is seen again and gone again.
    func keep(_ decision: PendingDecision) async -> Bool {
        guard case .question(let entry) = decision.kind, let unanswerable = entry.unanswerable else { return false }
        let host = decision.hostIsLocal ? nil : decision.host
        return await act(decision, done: String(localized: "Back in Your turn."), sent: nil) { client, _ in
            try await client.keep(requestID: entry.requestID, episode: unanswerable.episode, host: host)
        }
    }

    /// Close all: exactly the listed questions, after the person's one
    /// confirmation; what was skipped is said.
    func closeAll(_ group: CloseAllGroup) async {
        guard let client else { return }
        let decisions = group.decisions
        let pairs: [(requestID: String, episode: String)] = decisions.compactMap { decision in
            guard case .question(let entry) = decision.kind, let unanswerable = entry.unanswerable else { return nil }
            return (entry.requestID, unanswerable.episode)
        }
        guard !pairs.isEmpty else { return }
        let mine = session
        let ids = Set(decisions.map(\.id))
        busy.formUnion(ids)
        closeAllResult = nil
        defer { busy.subtract(ids) }
        do {
            let outcome = try await client.closeUnanswerable(pairs, host: group.local ? nil : group.host)
            guard session == mine else { return }
            let text = Self.closeAllText(outcome)
            closeAllResult = (outcome.skipped.isEmpty, group.local ? text : "\(group.host): \(text)")
            await refresh()
            await refreshHistory()
        } catch {
            guard session == mine else { return }
            let message = handle(error, session: mine)
            // A 401 unpaired this device: nothing of the old pairing stays.
            guard session == mine else { return }
            closeAllResult = (false, group.local ? message : "\(group.host): \(message)")
        }
    }

    static func closeAllText(_ outcome: TendCloseOutcome) -> String {
        let closed = outcome.closed.count == 1
            ? String(localized: "Closed 1 question.")
            : String(localized: "Closed \(outcome.closed.count) questions.")
        guard !outcome.skipped.isEmpty else { return closed }
        let reasons = outcome.skipped.map { "\($0.requestID) (\($0.reason))" }.joined(separator: "; ")
        return closed + " " + String(localized: "Skipped \(outcome.skipped.count): \(reasons)")
    }

    func review(_ decision: PendingDecision, _ disposition: TendReviewDisposition, note: String? = nil, option: String? = nil) async -> Bool {
        guard case .result(let item) = decision.kind else { return false }
        let host = decision.hostIsLocal ? nil : decision.host
        let done = switch disposition {
        case .accepted, .acceptIncomplete: String(localized: "Accepted.")
        case .returned: String(localized: "Returned.")
        case .withdrawn: String(localized: "Withdrawn.")
        }
        let generation = submitsDecisions ? item.generation : nil
        let sent = "review\u{0}\(disposition.rawValue)\u{0}\(option ?? "")\u{0}\(generation.map(String.init) ?? "")\u{0}\(note ?? "")"
        var decided: TendReviewItem?
        let keeping = { (key: String) in
            KeptDecision(card: decision.id, kind: .review, item: item.id, host: host, hostNode: decision.hostNode, submission: key, generation: generation, sent: sent, title: decision.title, disposition: disposition.rawValue, note: note, option: option, at: Date())
        }
        let ok = await act(decision, done: done, sent: sent, keeping: keeping) {
            decided = try await $0.reviewDecided(id: item.id, disposition: disposition, note: note, option: option, host: host, submission: $1, generation: generation).item
        }
        if ok, let decided, decided.disposition?.kind == "accepted", decided.workClose?.isDone == true,
           decided.target.kind == "work", let workspace = decided.target.workspace, let work = decided.target.work {
            finishedTask = FinishedTask(workspace: workspace, work: work, title: decided.summary,
                                        host: decision.host, remote: host != nil,
                                        hostCanFinish: host == nil || controls(decision.host))
        }
        return ok
    }
}

// MARK: - Kept across a relaunch (C3-C)

extension AppModel {
    /// This pairing's kept decisions, read once.
    private func loadKept() -> String? {
        guard let pairing else { return nil }
        let scope = KeptDecisionStore.scope(pairing)
        if keptScope != scope {
            keptScope = scope
            kept = KeptDecisionStore.load(scope: scope)
        }
        return scope
    }

    /// Keep (or, with nil, forget) a card's decision across a relaunch.
    /// Forgetting names the submission: a newer decision kept for the card
    /// is never forgotten for an older one.
    fileprivate func keep(_ card: String, _ entry: KeptDecision?, submission: String? = nil) {
        guard let scope = loadKept() else { return }
        let before = kept
        if let entry {
            kept.removeAll { $0.card == card }
            kept.append(entry)
        } else {
            kept.removeAll { $0.card == card && (submission == nil || $0.submission == submission) }
        }
        if kept != before { KeptDecisionStore.save(scope: scope, entries: kept) }
    }

    /// Once per session, after the device read: ask what became of each
    /// kept decision. Asking never sends one again. A dashboard too old to
    /// answer leaves each one "Couldn't confirm", with Send again.
    fileprivate func checkKept(supported: Bool, session mine: UUID) async {
        guard let client, session == mine, keptChecked != mine, loadKept() != nil else { return }
        keptChecked = mine
        for entry in kept where entry.startRecovery == true {
            settleKept(entry, nil)
        }
        for entry in kept {
            var receipt: DecisionReceipt?
            if supported {
                do {
                    receipt = try await client.checkSubmission(entry)
                } catch DashboardError.signedOut {
                    _ = handle(DashboardError.signedOut, session: mine)
                    return
                } catch {
                    receipt = nil
                }
            }
            guard session == mine, !busy.contains(entry.card),
                  kept.contains(where: { $0.card == entry.card && $0.submission == entry.submission }) else { continue }
            settleKept(entry, receipt)
        }
    }

    private func settleKept(_ entry: KeptDecision, _ receipt: DecisionReceipt?) {
        let plan = KeptPlan(receipt)
        if !plan.keep { keep(entry.card, nil, submission: entry.submission) }
        if entry.startRecovery != true, plan.draft, entry.draft != nil || entry.option != nil { restoredDrafts[entry.card] = entry }
        // The card's own button sends this same submission again; after a
        // change it is a new decision under a new key. A newer key on the
        // card is left alone.
        let held = submissions[entry.card]
        if plan.resend, held == nil || held?.key == entry.submission {
            submissions[entry.card] = (entry.sent, entry.submission)
        } else if !plan.resend {
            dropSubmission(entry.card, entry.submission)
        }
        let recheck = entry.startRecovery == true && plan.notice == .unknown
        let earlierRecovery = entry.startRecovery == true && receipt?.state == "recorded_earlier"
        let text = if recheck, let host = entry.host {
            String(localized: "Recovery on \(host) is unconfirmed. Check its status before trying again.")
        } else if earlierRecovery, let receipt {
            receipt.text
        } else if entry.startRecovery == true, plan.notice == .recorded, let host = receipt?.host {
            String(localized: "Recovery request recorded on \(host).")
        } else {
            plan.text(receipt)
        }
        let notice = KeptNotice(kept: entry, text: text, ok: plan.notice == .recorded && !earlierRecovery, resend: plan.resend && !recheck, recheck: recheck, earlierRecovery: earlierRecovery)
        keptNotices.removeAll { $0.id == entry.card }
        keptNotices.append(notice)
    }

    func recoveryNeedsCheck(_ card: String) -> Bool {
        !submitsDecisions || keptNotices.contains {
            $0.id == card && $0.kept.startRecovery == true && ($0.recheck || $0.ok || $0.earlierRecovery)
        }
    }

    func recheckRecovery(_ notice: KeptNotice) async {
        guard let client, current(notice), notice.recheck, !busy.contains(notice.id) else { return }
        let mine = session
        busy.insert(notice.id)
        defer { busy.remove(notice.id) }
        do {
            let receipt = try await client.checkSubmission(notice.kept)
            guard session == mine, current(notice) else { return }
            settleKept(notice.kept, receipt)
            await refresh()
        } catch {
            guard session == mine else { return }
            if case DashboardError.signedOut = error { _ = handle(error, session: mine) }
        }
    }

    /// The card takes back its draft once.
    func takeRestoredDraft(_ card: String) -> KeptDecision? {
        restoredDrafts.removeValue(forKey: card)
    }

    private func dropSubmission(_ card: String, _ submission: String) {
        if submissions[card]?.key == submission { submissions[card] = nil }
    }

    /// Whether `notice` is still the one shown for its card: a decision
    /// made on the card meanwhile retires it.
    private func current(_ notice: KeptNotice) -> Bool {
        keptNotices.contains { $0.id == notice.id && $0.kept.submission == notice.kept.submission }
    }

    /// Send again, pressed on a kept decision: the same submission, as it
    /// was kept. It shares the card's busy state; whatever it finds touches
    /// only this submission's own record.
    func sendKept(_ notice: KeptNotice) async {
        let entry = notice.kept
        guard let client, current(notice), notice.resend, (entry.startRecovery != true || operates), !busy.contains(entry.card) else { return }
        let mine = session
        busy.insert(entry.card)
        defer { busy.remove(entry.card) }
        do {
            var receipt: DecisionReceipt?
            switch entry.kind {
            case .request:
                receipt = try await client.answer(requestID: entry.item, answer: entry.answer ?? "", declined: entry.declined ?? false, approval: entry.approval, host: entry.host, submission: entry.submission, generation: entry.generation)
            case .review:
                guard let disposition = entry.disposition.flatMap(TendReviewDisposition.init(rawValue:)) else { return }
                receipt = try await client.review(id: entry.item, disposition: disposition, note: entry.note, option: entry.option, host: entry.host, submission: entry.submission, generation: entry.generation)
            }
            guard session == mine else { return }
            keep(entry.card, nil, submission: entry.submission)
            dropSubmission(entry.card, entry.submission)
            if restoredDrafts[entry.card]?.submission == entry.submission { restoredDrafts[entry.card] = nil }
            if current(notice), let index = keptNotices.firstIndex(where: { $0.id == notice.id }) {
                if entry.startRecovery == true, let host = receipt?.host {
                    keptNotices[index].text = String(localized: "Recovery request recorded on \(host).")
                } else {
                    keptNotices[index].text = String(localized: "Recorded.")
                }
                keptNotices[index].ok = true
                keptNotices[index].resend = false
                failures[entry.card] = nil
            }
            await refresh()
            await refreshHistory()
        } catch DashboardError.decided(let receipt) {
            guard session == mine else { return }
            if current(notice) {
                settleKept(entry, receipt)
            } else if !KeptPlan(receipt).keep {
                keep(entry.card, nil, submission: entry.submission)
            }
        } catch {
            guard session == mine else { return }
            if entry.startRecovery == true, Self.unconfirmed(error), current(notice) {
                settleKept(entry, nil)
                return
            }
            let text = Self.unconfirmed(error) ? DecisionReceipt.stillPending : handle(error, session: mine)
            if current(notice), let index = keptNotices.firstIndex(where: { $0.id == notice.id }) { keptNotices[index].text = text }
        }
    }

    /// Dismiss a notice; on one not yet settled, the kept decision is
    /// discarded unsent.
    func dismissKept(_ notice: KeptNotice) {
        guard !busy.contains(notice.id) else { return }
        keptNotices.removeAll { $0.id == notice.id }
        guard notice.resend else { return }
        keep(notice.kept.card, nil, submission: notice.kept.submission)
        dropSubmission(notice.kept.card, notice.kept.submission)
        if restoredDrafts[notice.kept.card]?.submission == notice.kept.submission { restoredDrafts[notice.kept.card] = nil }
    }
}

extension AppModel {
    /// Create PR or Clean up on `task`, previewed without a token.
    func taskFinish<Value: Decodable>(_ command: String, _ task: FinishedTask, token: String?) async throws -> Value {
        guard let client else { throw DashboardError.signedOut }
        guard canFinishTasks, task.hostCanFinish else { throw DashboardError.notAllowed }
        return try await client.taskFinish(command, workspace: task.workspace, work: task.work,
                                           host: task.remote ? task.host : nil, token: token)
    }
}

/// A task whose accepted result closed it, offered Create PR and Clean up.
struct FinishedTask: Identifiable, Equatable, Sendable {
    let workspace: String
    let work: String
    let title: String

    let host: String
    let remote: Bool
    let hostCanFinish: Bool

    var id: String { "\(host):\(workspace)/\(work)" }
}

// MARK: - Notifications

/// What a notification's button did.
enum PushActOutcome: Equatable, Sendable {
    /// Decided; what to say.
    case done(String)
    /// A check failed before anything was sent: nothing was decided.
    case refused(PushRefusal)
    /// The decision was sent and its answer lost: it may have been taken.
    case unknown
}

extension AppModel {
    /// The person's choice, on this phone only (not a secret).
    static let notificationsKey = "notificationsWanted"
    static let notificationContentKey = "notificationContent"

    var notificationsWanted: Bool {
        get { UserDefaults.standard.bool(forKey: Self.notificationsKey) }
        set { UserDefaults.standard.set(newValue, forKey: Self.notificationsKey) }
    }

    var notificationContentWanted: Bool {
        get { UserDefaults.standard.bool(forKey: Self.notificationContentKey) }
        set { UserDefaults.standard.set(newValue, forKey: Self.notificationContentKey) }
    }

    /// The APNs environment this build's entitlement names.
    static var pushEnvironment: String {
        #if DEBUG
        "development"
        #else
        "production"
        #endif
    }

    /// The host's fingerprint of a registration (`PushRow::registration`):
    /// hex of the first 16 bytes of SHA-256(token NUL environment NUL
    /// channel NUL), the token as lower-case hex. Never the token itself.
    nonisolated static func registrationFingerprint(token: String, environment: String, channel: String) -> String {
        var message = Data()
        for part in [token.lowercased(), environment, channel] {
            message.append(Data(part.utf8))
            message.append(0)
        }
        return SHA256.hash(data: message).prefix(16).map { String(format: "%02x", $0) }.joined()
    }

    /// iOS gave this phone a token (at every launch, and when it changes).
    func receivedAPNsToken(_ token: Data) async {
        apnsToken = token.map { String(format: "%02x", $0) }.joined()
        await syncPush()
    }

    /// The person changed what they want: register, refresh or remove.
    func registerPush() async { await syncPush() }

    /// Stop notifications for this phone, here and on the host, whatever a
    /// registration in flight answers.
    func unregisterPush() async {
        notificationsWanted = false
        await syncPush()
    }

    /// Bring the host's registration and the binding kept here to what the
    /// person wants now. One run at a time: a request while one runs makes
    /// it run again, so the last wish always wins, and every answer is
    /// checked against the pairing it was asked for.
    func syncPush() async {
        if pushSyncing {
            pushSyncAgain = true
            return
        }
        pushSyncing = true
        defer { pushSyncing = false }
        repeat {
            pushSyncAgain = false
            await syncPushOnce()
        } while pushSyncAgain
    }

    private func syncPushOnce() async {
        guard let client, let pairing else { return }
        let mine = session
        let wanted = notificationsWanted && pushSupport?.enabled == true
        if wanted, let token = apnsToken, let support = pushSupport {
            let content = notificationContentWanted
            // The host already holds exactly this: iOS hands the same token
            // at every launch, and every foregrounding re-reads the device.
            // The binding must still be what the host's offer gives now (its
            // content switch, this build's environment), or registering again
            // refreshes it, or says why not.
            if let binding = pairing.push, case .some(.some(let held)) = hostPushRegistration,
               held.content == content,
               binding.content == (content && support.contentAllowed),
               support.environments.contains(Self.pushEnvironment),
               held.registration == Self.registrationFingerprint(token: token, environment: Self.pushEnvironment, channel: binding.channel) {
                return
            }
            var write = beginPushWrite()
            defer { pushWritesInFlight -= 1 }
            do {
                let answer = try await client.registerPush(token: token, environment: Self.pushEnvironment, content: content)
                guard session == mine, self.pairing?.token == pairing.token else { return }
                switch answer {
                case .on(let binding):
                    // Only a write no other overlapped says what the host
                    // holds: the order they reach the host is not known.
                    if soleWrite(write) {
                        pushWrittenAt = Date()
                        hostPushRegistration = .some(DeviceInfo.HostPushRegistration(
                            registration: Self.registrationFingerprint(token: token, environment: Self.pushEnvironment, channel: binding.channel),
                            content: content
                        ))
                    } else {
                        hostPushRegistration = nil
                    }
                    // Turned off while the host answered: undo it now.
                    guard notificationsWanted else {
                        pushSyncAgain = true
                        return
                    }
                    if keep(binding) {
                        pushProblem = nil
                    } else {
                        // A registration this phone cannot act on: take it back.
                        pushProblem = String(localized: "Could not keep the notification key in this device's Keychain. Notifications stay off; try again.")
                        write = beginPushWrite()
                        let removed = (try? await client.removePush()) != nil
                        settle(write, as: removed && session == mine ? .some(nil) : nil)
                        pushWritesInFlight -= 1
                    }
                case .off(let reason):
                    settle(write, as: .some(nil))
                    _ = keep(nil)
                    pushProblem = reason == "environment"
                        ? String(localized: "This dashboard's notification key does not serve this build of the app.")
                        : String(localized: "This dashboard does not send notifications.")
                }
            } catch {
                guard session == mine else { return }
                pushProblem = error.localizedDescription
            }
        } else if !notificationsWanted, pairing.push != nil || pushRemovalOwed {
            // Off: remove on the host whether or not a binding was kept here.
            let write = beginPushWrite()
            defer { pushWritesInFlight -= 1 }
            do {
                try await client.removePush()
                guard session == mine, self.pairing?.token == pairing.token else { return }
                settle(write, as: .some(nil))
                pushRemovalOwed = false
                _ = keep(nil)
            } catch {
                guard session == mine else { return }
                pushProblem = error.localizedDescription
            }
        }
    }

    /// A push write starts: what the host holds is unknown until it is
    /// answered, and any answer or read from before it no longer counts.
    /// The caller ends it (`pushWritesInFlight -= 1`).
    private func beginPushWrite() -> Int {
        hostPushRegistration = nil
        pushWrites += 1
        pushWritesInFlight += 1
        return pushWrites
    }

    /// Whether `write`, still counted in flight, overlapped no other write.
    private func soleWrite(_ write: Int) -> Bool {
        pushWrites == write && pushWritesInFlight == 1
    }

    /// A write was answered: what the host holds, if no other write
    /// overlapped it, else unknown.
    private func settle(_ write: Int, as held: DeviceInfo.HostPushRegistration??) {
        hostPushRegistration = soleWrite(write) ? held : nil
    }

    /// Set when the person turns notifications off, until the host says it
    /// dropped this phone: a registration may exist with no binding here.
    private var pushRemovalOwed: Bool {
        get { UserDefaults.standard.bool(forKey: "pushRemovalOwed") }
        set { UserDefaults.standard.set(newValue, forKey: "pushRemovalOwed") }
    }

    /// The switch in Settings or the offer card turned notifications off.
    func turnNotificationsOff() async {
        pushRemovalOwed = true
        await unregisterPush()
    }

    #if DEBUG
    /// UI tests: a binding as a registration would give, without a host
    /// that sends to Apple.
    func adoptTestBinding(_ binding: PushBinding) { _ = keep(binding) }
    #endif

    /// Keep (or drop) the binding with the pairing; false when the Keychain
    /// would not take it.
    @discardableResult
    private func keep(_ binding: PushBinding?) -> Bool {
        guard var pairing else { return false }
        guard pairing.push != binding else { return true }
        pairing.push = binding
        guard CredentialStore.save(pairing) else { return false }
        phase = .paired(pairing)
        return true
    }

    /// A tapped notification: Home, Your turn, and its item once a fresh
    /// read finds it. One from another pairing only opens the app.
    func open(_ payload: PushPayload) async {
        guard let binding = pairing?.push, binding.channel == payload.channel else { return }
        showHome += 1
        pushFocus = payload
        await refresh()
        focusPushedItem()
    }

    /// Mark the item a notification named, if the queue holds it now.
    func focusPushedItem() {
        guard let payload = pushFocus, let key = pairing?.push?.refKey, loaded else { return }
        pushFocus = nil
        let match = pending.first { $0.host == payload.host && PushRef.of(key: key, $0) == payload.ref }
        focusedDecision = match?.id
        if match == nil {
            outcome = String(localized: "That item was already decided, or is no longer waiting.")
        }
    }

    /// A notification's button. Every check is made on what the host says
    /// now (the item, and whether it still allows content); anything
    /// missing refuses, and nothing is decided.
    func act(on payload: PushPayload, action: String, text: String?) async -> PushActOutcome {
        guard let client, let started = pairing else { return .refused(.otherChannel) }
        let mine = session
        guard let info = try? await client.device(), let fresh = try? await client.queue().first(where: { $0.alias == payload.host }) else {
            return .refused(.incompleteRead)
        }
        // Signed out, paired again, or turned off while reading.
        guard session == mine, let now = pairing, now.token == started.token else { return .refused(.otherChannel) }
        pushSupport = info.push
        let checked = PushActionCheck.verify(
            payload,
            binding: now.push,
            contentSwitch: notificationsWanted && notificationContentWanted,
            hostAllowsContent: info.push?.enabled == true && info.push?.contentAllowed == true,
            fresh: fresh
        )
        let decision: PendingDecision
        switch checked {
        case .success(let found): decision = found
        case .failure(let refusal): return .refused(refusal)
        }
        let host = decision.hostIsLocal ? nil : decision.host
        // One submission for this button press, sent again once if its
        // answer is lost: the host reads what it recorded first
        // (`decision_submission_v1`).
        let keyed = info.features.contains("decision_submission")
        let submission = keyed ? UUID().uuidString.lowercased() : nil
        // Kept across a relaunch like a decision made at Home (C3-C):
        // saved before it is sent, forgotten once settled either way.
        func remember(_ kind: KeptDecision.Kind, _ item: String, _ generation: UInt64?, _ sent: String, _ answer: String?, _ disposition: TendReviewDisposition?, _ note: String?) {
            guard let submission else { return }
            keep(decision.id, KeptDecision(card: decision.id, kind: kind, item: item, host: host, submission: submission, generation: generation, sent: sent, title: decision.title, answer: answer, declined: answer == nil ? nil : false, disposition: disposition?.rawValue, note: note, at: Date()))
        }
        let outcome = await notificationDecide(action: action, text: text, decision: decision, host: host, client: client, submission: submission, keyed: keyed, remember: remember)
        if case .unknown = outcome {} else if session == mine, let submission { keep(decision.id, nil, submission: submission) }
        return outcome
    }

    private func notificationDecide(action: String, text: String?, decision: PendingDecision, host: String?, client: DashboardClient, submission: String?, keyed: Bool, remember: (KeptDecision.Kind, String, UInt64?, String, String?, TendReviewDisposition?, String?) -> Void) async -> PushActOutcome {
        func twice(_ send: () async throws -> Void) async throws {
            do {
                try await send()
            } catch where keyed && Self.unconfirmed(error) {
                try await send()
            }
        }
        do {
            switch (action, decision.kind) {
            case (PushCategory.accept, .result(let item)):
                let generation = keyed ? item.generation : nil
                remember(.review, item.id, generation, "review\u{0}accepted\u{0}\u{0}\(generation.map(String.init) ?? "")\u{0}", nil, .accepted, nil)
                try await twice { _ = try await client.review(id: item.id, disposition: .accepted, note: nil, option: nil, host: host, via: "notification", submission: submission, generation: generation) }
                return .done(String(localized: "Accepted."))
            case (PushCategory.sendBack, .result(let item)):
                // The note is optional: an empty one returns it without.
                let note = text?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false ? text : nil
                let generation = keyed ? item.generation : nil
                remember(.review, item.id, generation, "review\u{0}returned\u{0}\u{0}\(generation.map(String.init) ?? "")\u{0}\(note ?? "")", nil, .returned, note)
                try await twice { _ = try await client.review(id: item.id, disposition: .returned, note: note, option: nil, host: host, via: "notification", submission: submission, generation: generation) }
                return .done(String(localized: "Returned."))
            case (PushCategory.answer, .question(let entry)):
                guard !decision.isRemoteStart, let text, !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return .refused(.changed) }
                // A typed answer is not an approval: Approve or Decline at Home.
                guard !decision.isApproval else { return .refused(.otherKind) }
                // The generation the notification showed: the question as
                // asked. One the host cannot say is decided at Home.
                if keyed, entry.generation != 0 { return .refused(.changed) }
                let generation: UInt64? = keyed ? 0 : nil
                remember(.request, entry.requestID, generation, "answer\u{0}false\u{0}\(generation.map(String.init) ?? "")\u{0}\(text)", text, nil, nil)
                try await twice { _ = try await client.answer(requestID: entry.requestID, answer: text, declined: false, host: host, via: "notification", submission: submission, generation: generation) }
                return .done(String(localized: "Answered."))
            default:
                return .refused(.otherKind)
            }
        } catch let error as DashboardError {
            // A 4xx is the host refusing: nothing was decided. A 5xx (a
            // relay to another host, say) or a lost answer may have come
            // after the decision was taken.
            switch error {
            case .decided: return .refused(.changed)
            case .server(let status, _) where (400..<500).contains(status): return .refused(.changed)
            case .signedOut: return .refused(.otherChannel)
            default: return .unknown
            }
        } catch {
            return .unknown
        }
    }
}

/// One host's Close all: exactly its listed questions.
struct CloseAllGroup: Hashable, Identifiable {
    let host: String
    /// The host this app is paired with.
    let local: Bool
    let decisions: [PendingDecision]

    var id: String { host }
}

/// Why another host's folded questions cannot be kept, or closed, here.
struct CantAnswerNote: Hashable, Identifiable {
    enum Reason: Hashable {
        case observeOnly, upgrade, closeOff
    }

    let host: String
    let reason: Reason

    var id: String { host }

    var text: String {
        switch reason {
        case .observeOnly: String(localized: "\(host) is observe-only: keep or close its questions there.")
        case .upgrade: String(localized: "Keep or close \(host)'s questions on that host, or upgrade tend there.")
        case .closeOff: String(localized: "Close all is turned off on \(host); Keep still works.")
        }
    }
}

/// One result's changes as far as they were read (the Mac's
/// `ReviewEvidenceEntry`): a view observes only its own.
@MainActor
@Observable
final class EvidenceEntry {
    enum Phase: Equatable, Sendable {
        case loading
        case read(ReviewEvidence)
        case failed(String)
    }

    let host: String
    let local: Bool
    fileprivate(set) var phase: Phase?
    /// The read in flight: a reply to an older one never lands.
    @ObservationIgnored fileprivate var token: UUID?

    init(host: String, local: Bool) {
        self.host = host
        self.local = local
    }

    /// Forget it and fence the read in flight.
    fileprivate func reset() {
        token = nil
        if phase != nil { phase = nil }
    }

    /// A second read could help: it failed, or the host could not serve it
    /// just now (busy, timed out, unreachable).
    var retryable: Bool {
        switch phase {
        case .failed?: true
        case .read(let evidence)?: evidence.transient
        default: false
        }
    }
}
