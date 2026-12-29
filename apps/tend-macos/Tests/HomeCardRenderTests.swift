import AppKit
import Foundation
import SwiftUI
import Testing
@testable import Tend

/// Renders Home's cards off-screen, light and dark, so a card that fails to
/// lay out fails a test. Set TEND_RENDER_DIR (TEST_RUNNER_TEND_RENDER_DIR
/// through xcodebuild) to write each image there for a look.
@MainActor
private func render<V: View>(_ view: V, name: String, scheme: ColorScheme, width: CGFloat = 340) throws -> NSImage {
    let renderer = ImageRenderer(content: view
        .frame(width: width)
        .padding(16)
        .background(TendSurfacePalette.workspace(for: scheme))
        .environment(\.colorScheme, scheme))
    renderer.scale = 2
    let image = try #require(renderer.nsImage, "\(name) did not render")
    if let dir = ProcessInfo.processInfo.environment["TEND_RENDER_DIR"],
       let tiff = image.tiffRepresentation,
       let png = NSBitmapImageRep(data: tiff)?.representation(using: .png, properties: [:]) {
        try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(name)-\(scheme == .dark ? "dark" : "light").png"))
    }
    return image
}

/// Draws a view the way a window does, in an off-screen window, so scroll
/// views and lazy stacks lay out their content (ImageRenderer leaves them
/// empty).
@MainActor
private func snapshot<V: View>(_ view: V, name: String, scheme: ColorScheme, size: CGSize) throws -> NSBitmapImageRep {
    let host = NSHostingView(rootView: view
        .frame(width: size.width, height: size.height)
        .background(TendSurfacePalette.workspace(for: scheme))
        .environment(\.colorScheme, scheme))
    host.frame = CGRect(origin: .zero, size: size)
    let window = NSWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
    window.appearance = NSAppearance(named: scheme == .dark ? .darkAqua : .aqua)
    window.contentView = host
    window.setFrameOrigin(NSPoint(x: -10_000, y: -10_000))
    window.orderBack(nil)
    defer { window.orderOut(nil) }
    // Let SwiftUI lay out and the lazy stacks fill in.
    for _ in 0..<5 {
        host.layoutSubtreeIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
    }
    let rep = try #require(host.bitmapImageRepForCachingDisplay(in: host.bounds), "\(name) did not render")
    host.cacheDisplay(in: host.bounds, to: rep)
    if let dir = ProcessInfo.processInfo.environment["TEND_RENDER_DIR"],
       let png = rep.representation(using: .png, properties: [:]) {
        try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(name)-\(scheme == .dark ? "dark" : "light").png"))
    }
    return rep
}

private let local = TendFleetHostIdentity(alias: "local", local: true, state: "online", mode: "local")

private func longQuestion() throws -> FleetDecision {
    let object: [String: Any] = [
        "request_id": "req_1", "body": "The migration touches every host's data directory.",
        "from_session_id": "s1", "from_pane": "%3", "from_alias": "impl",
        "created_at": "2026-11-16T01:00:00Z",
        "decision": [
            "needed": "How should the storage migration roll out?",
            "options": [
                "Ship it behind a flag first, enable it on jiun-mini for a day, then turn it on for every host once the nightly backup finished cleanly",
                "Migrate everything now",
                "Hold it until the next release:\nthe schema may still change and a second migration would be needed",
            ],
            "recommendation": "Flag first",
        ],
    ]
    let entry = try JSONDecoder().decode(TendHumanRequestEntry.self, from: JSONSerialization.data(withJSONObject: object))
    return FleetDecision(humanRequest: entry, host: local)
}

@MainActor
@Test func aDecisionWithLongOptionsShowsEveryLine() throws {
    let decision = try longQuestion()
    for scheme in [ColorScheme.light, .dark] {
        let card = FleetDecisionCard(decision: decision, openRevision: { _ in }, answer: { _ in true }, decide: { _, _ in true })
        let wrapped = try render(card, name: "decision-long-options", scheme: scheme)
        // A third option of one short line would leave the card far
        // shorter: every line of every option takes its own height.
        let short = FleetDecisionCard(
            decision: try FleetDecision.withOptions(["A", "B", "C"], from: decision),
            openRevision: { _ in }, answer: { _ in true }, decide: { _, _ in true })
        let compact = try render(short, name: "decision-short-options", scheme: scheme)
        #expect(wrapped.size.height > compact.size.height + 50, "\(wrapped.size) vs \(compact.size)")
    }
}

// MARK: - Both layouts

private let mini = TendFleetHostIdentity(alias: "jiun-mini", local: false, state: "online", mode: "control")

private func hosted(_ id: String, state: String, at: String, host: TendFleetHostIdentity = mini) throws -> TendHostedAgent {
    let object: [String: Any] = [
        "kind": "claude_code", "agent_session_id": id, "state": state, "state_entered_at": at,
    ]
    let agent = try JSONDecoder().decode(TendAgent.self, from: JSONSerialization.data(withJSONObject: object))
    return TendHostedAgent(host: host, agent: agent, pane: nil)
}

private func sampleWork(
    _ id: String, _ title: String, lane: FleetLane, headline: String, minutesAgo: Double,
    repo: String = "tend", stages: [FleetWorkStage.State]? = nil, host: TendFleetHostIdentity = mini
) throws -> FleetWork {
    let at = Date.now.addingTimeInterval(-minutesAgo * 60)
    let state = switch lane {
    case .needsYou: "waiting_input"
    case .running: "working"
    case .finished: "idle"
    }
    let agent = try hosted(id, state: state, at: ISO8601DateFormatter().string(from: at), host: host)
    return FleetWork(
        source: .agent(id),
        title: title,
        repo: repo,
        lane: lane,
        stages: (stages ?? [lane == .needsYou ? .needsYou : .running]).enumerated().map { index, state in
            FleetWorkStage(name: ["Implement", "Review", "Ship"][index % 3], owner: "claude · \(host.alias)", state: state, kind: "claude_code")
        },
        headline: headline,
        since: at,
        agents: [agent],
        focus: agent,
        handledLimit: false,
        lastChange: at
    )
}

@MainActor
private func sampleBoard() throws -> (works: [FleetWork], decisions: [FleetDecision]) {
    let works = [
        try sampleWork("w1", "Sandbox location for the bench", lane: .needsYou,
                       headline: "Where should the sandbox live? /tmp is cleared on reboot, the data dir is shared with the real tendd.",
                       minutesAgo: 95),
        try sampleWork("w2", "Fix the tour exit race", lane: .running, headline: "Running the onboarding tests again after the fix",
                       minutesAgo: 3, stages: [.done, .running, .waiting]),
        try sampleWork("w3", "Release notes for 0.11", lane: .running, headline: "Collecting merged PRs since v0.10.9",
                       minutesAgo: 40, repo: "site", host: local),
        try sampleWork("w4", "Lockfile check in CI", lane: .finished, headline: "Added a --locked build; CI fails on a stale Cargo.lock",
                       minutesAgo: 12, stages: [.done]),
        try sampleWork("w5", "Menu bar idle CPU", lane: .finished, headline: "Idle CPU down to 0.3% in a 15 s sample",
                       minutesAgo: 300, stages: [.done, .done]),
    ].sorted(by: FleetBoard.order)
    return (works, [try longQuestion()])
}

@MainActor
private func board(_ layout: FleetCardLayout, works: [FleetWork], decisions: [FleetDecision], selectedID: String? = nil) -> some View {
    HStack(alignment: .top, spacing: 12) {
        ForEach(FleetLane.allCases) { lane in
            FleetLaneColumn(
                lane: lane,
                works: works.filter { $0.lane == lane },
                decisions: lane == .needsYou ? decisions : [],
                decisionCard: { decision in
                    FleetDecisionCard(decision: decision, openRevision: { _ in }, answer: { _ in true }, decide: { _, _ in true })
                },
                selectedID: selectedID,
                select: { _ in },
                open: { _ in },
                showsReviewed: .constant(false),
                layout: layout
            )
        }
    }
    .environment(\.fleetCardEmphasis, layout == .emphasis)
    .frame(height: 720)
}

@MainActor
@Test func bothCardLayoutsRenderInBothAppearances() throws {
    let (works, decisions) = try sampleBoard()
    for scheme in [ColorScheme.light, .dark] {
        _ = try snapshot(board(.emphasis, works: works, decisions: decisions).padding(16),
                         name: "home-emphasis", scheme: scheme, size: CGSize(width: 1100, height: 760))
        // The compact list beside its panel, a decision selected.
        let selected = FleetTurnItem.decision(decisions[0]).id
        let detail = FleetDecisionDetail(
            decision: decisions[0],
            card: FleetDecisionCard(decision: decisions[0], openRevision: { _ in }, answer: { _ in true }, decide: { _, _ in true }),
            openAsker: {},
            close: {}
        )
        let compact = HStack(spacing: 0) {
            board(.compact, works: works, decisions: decisions, selectedID: selected).padding(16)
            Divider()
            detail.frame(width: 400)
        }
        _ = try snapshot(compact, name: "home-compact", scheme: scheme, size: CGSize(width: 1400, height: 760))
        // Each emphasis card on its own, outside a scroll view.
        let cards = VStack(spacing: 8) {
            FleetDecisionCard(decision: decisions[0], openRevision: { _ in }, answer: { _ in true }, decide: { _, _ in true })
            ForEach(works) { work in
                FleetWorkCard(work: work, isSelected: work.id == "agent:w2", select: {})
            }
            // Right after a move: the "From …" mark on the meta line.
            FleetWorkCard(work: works[works.count - 1], isSelected: false, select: {}, movedFrom: .running)
        }
        .environment(\.fleetCardEmphasis, true)
        _ = try render(cards, name: "home-emphasis-cards", scheme: scheme)
        // A narrow lane right after a move: the mark folds to its arrow
        // before the host loses its name.
        let moved = FleetWorkCard(work: works[works.count - 1], isSelected: false, select: {}, movedFrom: .running)
            .environment(\.fleetCardEmphasis, true)
        _ = try render(moved, name: "home-moved-card-narrow", scheme: scheme, width: 260)
        let rows = VStack(spacing: 2) {
            FleetCompactRow(decision: decisions[0], isSelected: true) {}
            ForEach(works) { work in
                FleetCompactRow(work: work, isSelected: false, movedFrom: nil) {}
            }
        }
        _ = try render(rows, name: "home-compact-rows", scheme: scheme)
    }
}

@Test func theCardLayoutIsStoredByName() {
    // @AppStorage keeps the raw value; a renamed case would reset everyone.
    #expect(FleetCardLayout.allCases.map(\.rawValue) == ["focus", "emphasis", "compact"])
    #expect(FleetCardLayout(rawValue: "compact") == .compact)
}

private extension FleetDecision {
    /// The same request with other options.
    static func withOptions(_ options: [String], from decision: FleetDecision) throws -> FleetDecision {
        let object: [String: Any] = [
            "request_id": "req_2", "body": decision.summary, "from_session_id": "s1", "from_pane": "%3",
            "created_at": "2026-11-16T01:00:00Z",
            "decision": ["needed": decision.title, "options": options, "recommendation": "Flag first"],
        ]
        let entry = try JSONDecoder().decode(TendHumanRequestEntry.self, from: JSONSerialization.data(withJSONObject: object))
        return FleetDecision(humanRequest: entry, host: local)
    }
}

/// Your turn with its Can't be answered group, open: the live question in
/// the lane, the folded ones under it with why, since when and Keep.
@MainActor
@Test func theCantBeAnsweredGroupRendersInYourTurn() throws {
    func question(_ id: String, _ body: String, alias: String, unanswerable: [String: Any]?) throws -> FleetDecision {
        var object: [String: Any] = [
            "request_id": id, "body": body, "from_session_id": "s-\(id)", "from_pane": "%3", "from_alias": alias,
            "created_at": ISO8601DateFormatter().string(from: Date().addingTimeInterval(-4 * 86_400)),
        ]
        if let unanswerable { object["unanswerable"] = unanswerable }
        let entry = try JSONDecoder().decode(TendHumanRequestEntry.self, from: JSONSerialization.data(withJSONObject: object))
        return FleetDecision(humanRequest: entry, host: local)
    }
    let since = ISO8601DateFormatter().string(from: Date().addingTimeInterval(-2 * 86_400))
    let live = try question("rq_live", "Merge #12 now, or wait for the perf run?", alias: "impl", unanswerable: nil)
    let folded = [
        try question("rq_a", "Deploy the storage migration to jiun-mini?", alias: "deploy",
                     unanswerable: ["cause": "pane_gone", "episode": "ep_a", "since": since]),
        try question("rq_b", "Rotate the fleet keys before the release?", alias: "keys",
                     unanswerable: ["cause": "replaced", "episode": "ep_b", "since": since]),
    ]
    for scheme in [ColorScheme.light, .dark] {
        let column = FleetLaneColumn(
            lane: .needsYou,
            works: [],
            decisions: [live],
            decisionCard: { FleetDecisionCard(decision: $0, openRevision: { _ in }, answer: { _ in true }, decide: { _, _ in true }) },
            cantAnswer: FleetCantAnswerGroup(decisions: folded, count: 3, canKeep: true, canCloseAll: true, initiallyExpanded: true),
            selectedID: nil,
            select: { _ in },
            open: { _ in },
            showsReviewed: .constant(false)
        )
        .environment(\.fleetCardEmphasis, true)
        _ = try snapshot(column.padding(16), name: "home-cant-answer", scheme: scheme, size: CGSize(width: 420, height: 720))
    }
}

/// After Close all emptied the group, its report stays, every skipped
/// question in full.
@MainActor
@Test func theCloseAllReportOutlivesAnEmptiedGroup() throws {
    let skipped = (1...8).map { TendCloseOutcome.Skipped(requestID: "rq_\($0)", reason: "no longer unanswerable") }
    let text = FleetDecisions.closeAllText(TendCloseOutcome(closed: ["rq_0"], skipped: skipped))
    for scheme in [ColorScheme.light, .dark] {
        _ = try render(FleetCantAnswerGroup(decisions: [], count: 0, result: (false, text)),
                       name: "home-cant-answer-report", scheme: scheme)
    }
}

/// The "From …" mark comes and goes a few seconds after a move. It must not
/// change the card's height: when it sat beside the title, a long title
/// wrapped to another line while it showed, and the card (and every card
/// below it) jumped when it went.
@MainActor
@Test func theMoveMarkDoesNotChangeACardsHeight() throws {
    let titles = [
        "Sandbox location for the bench",
        "Make the release workflow wait for every build job before it publishes the notes",
        "Fix the tour exit race when the window closes before the last step finishes animating",
    ]
    for title in titles {
        let work = try sampleWork("m1", title, lane: .finished, headline: "Merged; CI green on every platform",
                                  minutesAgo: 2, stages: [.done, .done])
        func height(_ movedFrom: FleetLane?, _ card: Bool) -> CGFloat {
            let view: AnyView = card
                ? AnyView(FleetWorkCard(work: work, isSelected: false, select: {}, movedFrom: movedFrom)
                    .environment(\.fleetCardEmphasis, true))
                : AnyView(FleetCompactRow(work: work, isSelected: false, movedFrom: movedFrom) {})
            let host = NSHostingView(rootView: view.frame(width: 300))
            host.layoutSubtreeIfNeeded()
            return host.fittingSize.height
        }
        #expect(height(nil, true) == height(.running, true), "card: \(title)")
        #expect(height(nil, false) == height(.running, false), "row: \(title)")
    }
}

@Test func aYourTurnCardCarriesTheSharedAttentionMark() {
    // CARDS.md: a stripe-width bar and the card-your-turn fill, on decision
    // and work unit cards alike; other lanes keep the plain card fill.
    #expect(FleetEmphasisCardFrame.stripeWidth == 5)
    for scheme in [ColorScheme.light, .dark] {
        #expect(FleetEmphasisCardFrame.fill(.needsYou, scheme) == TendTheme.token(TendDesignTokens.cardYourTurn, scheme))
        #expect(FleetEmphasisCardFrame.fill(.running, scheme) == TendSurface.card(scheme))
        #expect(FleetEmphasisCardFrame.fill(.finished, scheme) == TendSurface.card(scheme))
    }
}
