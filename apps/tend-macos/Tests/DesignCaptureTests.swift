import AppKit
import Foundation
import SwiftUI
import Testing
@testable import Tend

// Screens of the whole app, drawn off-screen against a fixture tendd, for
// design reviews: Home (both card layouts, at full and minimum size, with
// one host and with three, the Review and Start Work sheets), Explore, Inbox, every Settings tab, the menu bar popover and the
// Welcome guide, light and dark. Runs only where the capture workflow
// (.github/workflows/mac-shots.yml, on a CI runner) sets TEND_CAPTURE_SOCKET
// to the demo fixture's sandboxed tendd and TEND_RENDER_DIR to where the
// PNGs go; the language is the test run's (`xcodebuild -testLanguage`).
//
// It only ever talks to that fixture: the socket must be the sandbox's own
// and already answering, and the model never starts or replaces a daemon.
// Nothing is shown on screen (a test host presents no window), and the
// preferences it changes are put back.

private let environment = ProcessInfo.processInfo.environment

@MainActor
@Suite(.serialized, .enabled(if: environment["TEND_CAPTURE_SOCKET"] != nil && environment["TEND_RENDER_DIR"] != nil))
struct DesignCaptureTests {
    private let directory = URL(fileURLWithPath: environment["TEND_RENDER_DIR"] ?? NSTemporaryDirectory())
    private let language = Locale.preferredLanguages.first.map { String($0.prefix(2)) } ?? "en"
    private let schemes: [ColorScheme] = [.light, .dark]

    /// The demo fixture's sandbox socket (scripts/tend-sandbox.sh): nothing else.
    static let fixtureSocket = "/tmp/tend-demo-sandbox/tendd.sock"

    @Test func everyScreen() async throws {
        let socket = try #require(environment["TEND_CAPTURE_SOCKET"])
        guard socket == Self.fixtureSocket,
              let type = try? FileManager.default.attributesOfItem(atPath: socket)[.type] as? FileAttributeType,
              type == .typeSocket else {
            Issue.record("TEND_CAPTURE_SOCKET must be the running fixture's \(Self.fixtureSocket), not \(socket)")
            return
        }
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let saved = savePreferences()
        defer { restorePreferences(saved) }
        // Every capture but the material ones draws the default, opaque sidebar.
        UserDefaults.standard.set(false, forKey: TendPreferences.sidebarMaterialKey)
        let model = AppModel(client: TendIPCClient(socketPath: socket), launchesDaemon: false)
        model.retryConnection()
        // The fixture's fleet, not just a host: demo-setup seeds a dozen agents.
        try await until("connected with the fixture's agents", timeout: 60) {
            model.connectionState == .connected && model.executionSnapshot.hostedAgents.count >= 10
        }
        // Let the board, the decision queue and the pane previews arrive.
        try await Task.sleep(for: .seconds(6))

        for scheme in schemes {
            try await workbench(model, scheme: scheme)
            try await settings(model, scheme: scheme)
            // The popover lists the agents the menu bar controller picked.
            let menuBar = TendMenuBarState()
            menuBar.agents = TendMenuBarAgentOrder.popoverAgents([], hosted: model.executionSnapshot.hostedAgents, unread: [])
            try await capture(TendMenuBarContent(
                model: model, state: menuBar, attention: model.attention,
                dismiss: {}, select: { _ in }, selectScope: { _ in }
            ).environmentObject(model), name: "menubar", scheme: scheme, size: CGSize(width: 380, height: 560), fit: true)
            try await capture(OnboardingView(model: model).environmentObject(model),
                              name: "onboarding", scheme: scheme, size: CGSize(width: 760, height: 600))
            for step in OnboardingStep.allCases where step != .welcome {
                try await capture(OnboardingView(model: model, initialStep: step).environmentObject(model),
                                  name: "onboarding-\(step)", scheme: scheme, size: CGSize(width: 760, height: 600))
            }
            try await capture(WorkTemplatesSheet(model: model).environmentObject(model),
                              name: "work-templates", scheme: scheme, size: CGSize(width: 960, height: 720))
            try await automation(model, scheme: scheme)
            // The fixture board has active tasks, so capture its empty content directly.
            try await capture(FleetEmptyBoard(model: model, showSessions: true).environmentObject(model),
                              name: "home-empty", scheme: scheme, size: CGSize(width: 1280, height: 800))
            try await capture(WhatsNewView(), name: "whats-new", scheme: scheme, size: CGSize(width: 560, height: 520), fit: true)
        }

        // Before tendd answers: what a window shows while it connects.
        let unconnected = AppModel(client: TendIPCClient(socketPath: "/tmp/tend-capture-\(UUID().uuidString).sock"), launchesDaemon: false)
        for scheme in schemes {
            try await capture(ContentView(model: unconnected).environmentObject(unconnected),
                              name: "home-unconnected", scheme: scheme, size: CGSize(width: 1280, height: 800))
        }
    }

    // MARK: - Screens

    private func workbench(_ model: AppModel, scheme: ColorScheme) async throws {
        let window = OffscreenWindow(ContentView(model: model).environmentObject(model), scheme: scheme, size: CGSize(width: 1440, height: 900))
        defer { window.close() }
        // Its status bar says "Connecting" for its first seconds.
        try await window.settle(seconds: 4)
        for _ in 0..<20 where window.text().contains("Connecting") { try await window.settle(seconds: 1) }
        for (layout, name) in [(FleetCardLayout.focus, "home"), (.emphasis, "home-board"), (.compact, "home-compact")] {
            UserDefaults.standard.set(layout.rawValue, forKey: TendPreferences.homeCardLayoutKey)
            model.select(.workBoard)
            try await window.settle(seconds: 2)
            try write(window.image(), text: window.text(), name: name, scheme: scheme)
        }
        UserDefaults.standard.set(FleetCardLayout.emphasis.rawValue, forKey: TendPreferences.homeCardLayoutKey)
        try await window.settle(seconds: 1)

        if environment["TEND_PARITY_CI"] != nil {
            let feed = model.homeBoard.decisionFeed
            await feed.loadTurn(model.client)
            let turn = try #require(feed.turn)
            let deferred = feed.decisions(model).filter { turn.cards[$0.id]?.lane == "deferred" }
            #expect(deferred.contains { $0.summary == "Review the cold-start benchmark after the release" })
            try await capture(
                FleetLaneColumn(
                    lane: .needsYou, works: [], number: FleetLaneNumber(
                        shown: turn.counts.yourTurn, partial: turn.counts.coverage == "partial"
                    ),
                    deferred: deferred.map(FleetTurnItem.decision),
                    later: { _ in FleetLaterMenu(deferred: true) { _ in } },
                    selectedID: nil, select: { _ in }, open: { _ in }, showsReviewed: .constant(false)
                ),
                name: "home-deferred", scheme: scheme, size: CGSize(width: 420, height: 380)
            )
        }

        // Home at the window's minimum size, both layouts.
        let narrow = OffscreenWindow(ContentView(model: model).environmentObject(model), scheme: scheme, size: Self.minimumWindow)
        defer { narrow.close() }
        for (layout, name) in [(FleetCardLayout.focus, "home-narrow"), (.emphasis, "home-board-narrow"), (.compact, "home-compact-narrow")] {
            UserDefaults.standard.set(layout.rawValue, forKey: TendPreferences.homeCardLayoutKey)
            try await narrow.settle(seconds: 2)
            try write(narrow.image(), text: narrow.text(), name: name, scheme: scheme)
        }
        UserDefaults.standard.set(FleetCardLayout.emphasis.rawValue, forKey: TendPreferences.homeCardLayoutKey)

        // The fixture's agents spread over three hosts, at both sizes.
        let hosts = Self.board(spreading: model)
        for (size, name) in [(CGSize(width: 1440, height: 900), "home-hosts"), (Self.minimumWindow, "home-hosts-narrow")] {
            let window = OffscreenWindow(FleetHomeView(model: model, homeBoard: hosts).environmentObject(model), scheme: scheme, size: size)
            defer { window.close() }
            try await window.settle(seconds: 2)
            try write(window.image(), text: window.text(), name: name, scheme: scheme)
        }

        // The Review sheet. Pressing its toolbar button through the
        // accessibility tree does not open it off-screen, so Home starts with
        // it up.
        let review = OffscreenWindow(FleetHomeView(model: model, homeBoard: model.homeBoard, presentsReview: true).environmentObject(model),
                                     scheme: scheme, size: CGSize(width: 1440, height: 900))
        defer { review.close() }
        try await review.settle(seconds: 3)
        try write(review.sheetImage(), text: review.sheetText(), name: "home-review", scheme: scheme)

        // A task's inspector: its conversation, then its Result (the
        // review filed for it, its changes) beside the board.
        if let unit = model.homeBoard.works.first(where: { $0.agents.contains { $0.agent.agentSessionID == "s-billing" } })
            ?? model.homeBoard.works.first {
            // In the list Home opens with, not the board.
            UserDefaults.standard.set(FleetCardLayout.focus.rawValue, forKey: TendPreferences.homeCardLayoutKey)
            defer { UserDefaults.standard.set(FleetCardLayout.emphasis.rawValue, forKey: TendPreferences.homeCardLayoutKey) }
            let inspector = OffscreenWindow(FleetHomeView(model: model, homeBoard: model.homeBoard, selecting: unit.id).environmentObject(model),
                                            scheme: scheme, size: CGSize(width: 1440, height: 900))
            defer { inspector.close() }
            try await inspector.settle(seconds: 3)
            try write(inspector.image(), text: inspector.text(), name: "home-inspector", scheme: scheme)
        }

        model.presentStartTask()
        // A busy runner takes longer to put the sheet up.
        for _ in 0..<10 where window.sheetImage() == nil { try await window.settle(seconds: 1) }
        try await window.settle(seconds: 2)
        if let sheet = window.sheetImage() { try write(sheet, text: window.sheetText(), name: "home-start-work", scheme: scheme) }
        model.isPresentingWorkStart = false
        window.closeSheet()

        for (selection, name) in [(TendSidebarSelection.watch, "explore"), (.inbox, "inbox"), (.ask, "ask")] {
            model.select(selection)
            try await window.settle(seconds: 3)
            for _ in 0..<10 where window.text().contains("Opening live screen") { try await window.settle(seconds: 1) }
            try write(window.image(), text: window.text(), name: name, scheme: scheme)
        }

        // The detail screens a sidebar row opens: a Work, an agent, a host.
        var details: [(TendSidebarSelection, String)] = []
        if let agent = model.hostedAgents.first { details.append((.agent(agent.id), "detail-agent")) }
        if let host = model.fleetHosts.first { details.append((.host(host.id), "detail-host")) }
        // Opened from Explore, whose side bar stays beside it.
        model.select(.watch)
        try await window.settle(seconds: 1)
        for (selection, name) in details {
            model.select(selection)
            try await window.settle(seconds: 2)
            try write(window.image(), text: window.text(), name: name, scheme: scheme)
        }

        // The fixture runs no managed Work, so the Work screen draws one
        // made of two of its agents (as an observed, tmux-tagged Work is).
        let work = model.workGroups.first ?? TendWorkGroup(
            identity: TendWorkIdentity(workspaceID: "tend", workID: "PROTOCOL-COMPAT"),
            pipelineRun: nil, participants: Array(model.hostedAgents.prefix(2)))
        let detail = OffscreenWindow(WorkDetailView(work: work, model: model).environmentObject(model),
                                     scheme: scheme, size: CGSize(width: 1180, height: 900))
        defer { detail.close() }
        try await detail.settle(seconds: 2)
        try write(detail.image(), text: detail.text(), name: "detail-work", scheme: scheme)

        // The opt-in sidebar material, list folded (Home) and shown
        // (Explore). Off-screen the window is never key, so the material
        // draws its inactive look; the title bar row stays opaque either way.
        UserDefaults.standard.set(true, forKey: TendPreferences.sidebarMaterialKey)
        for (selection, name) in [(TendSidebarSelection.workBoard, "home-material"), (.watch, "explore-material")] {
            model.select(selection)
            try await window.settle(seconds: 2)
            try write(window.image(), text: window.text(), name: name, scheme: scheme)
        }
        UserDefaults.standard.set(false, forKey: TendPreferences.sidebarMaterialKey)
        model.select(.workBoard)
    }

    private func settings(_ model: AppModel, scheme: ColorScheme) async throws {
        for tab in TendSettingsTab.allCases {
            TendSettingsOpener.select(tab)
            try await capture(TendSettingsView(model: model).environmentObject(model),
                              name: "settings-\(tab.rawValue)", scheme: scheme, size: CGSize(width: 820, height: 680))
        }
        TendSettingsOpener.select(.general)
    }

    /// The Automation rule editor, empty and with a rule filled in, and the
    /// free test sheet with one agent that would fire and one skipped.
    private func automation(_ model: AppModel, scheme: ColorScheme) async throws {
        let store = AutomationStore.shared
        var draft = TendAutomationRuleDraft()
        try await capture(AutomationRuleEditor(draft: draft, existingNames: [], model: model, store: store).environmentObject(model),
                          name: "automation-editor-new", scheme: scheme, size: CGSize(width: 720, height: 760), fit: true)
        draft.name = "nudge-waiting"
        draft.event = .idleFor
        draft.idleFor = "10m"
        draft.action = .sendPrompt
        draft.text = "Continue with the next step of the plan."
        try await capture(AutomationRuleEditor(draft: draft, existingNames: [], model: model, store: store).environmentObject(model),
                          name: "automation-editor", scheme: scheme, size: CGSize(width: 720, height: 760), fit: true)
        let report = try JSONDecoder().decode(TendAutomationTestReport.self, from: Data("""
        {"rule": "nudge-waiting", "enabled": true, "engine_enabled": true, "candidates": [
          {"pane": "%3", "agent_session_id": "s-billing", "agent": "billing", "state": "idle", "decision": "fire", "fire_at": "2026-11-22T09:10:00Z"},
          {"pane": "%5", "agent_session_id": "s-data", "agent": "data", "state": "working", "decision": "event_mismatch", "detail": "working for 2m"}
        ]}
        """.utf8))
        try await capture(AutomationTestSheet(report: report), name: "automation-test", scheme: scheme, size: CGSize(width: 560, height: 460))
    }

    /// The app window's minimum content size (ContentView's frame).
    static let minimumWindow = CGSize(width: 920, height: 580)

    /// A Home board of the fixture's own agents, each tmux session's agents
    /// moved together onto one of three hosts (this Mac and two named
    /// remotes), as a fleet of several machines shows them. Drawn only: the
    /// board follows nothing, and nothing is sent to these hosts.
    private static func board(spreading model: AppModel) -> FleetHomeBoard {
        let snapshot = model.executionSnapshot
        let board = FleetHomeBoard()
        guard let local = snapshot.hosts.first(where: \.local), let remote = local.remote else { return board }
        let aliases = [local.alias, "jiun-mini", "rtzr"]
        // Each tmux session (by its panes, which the snapshot matched to
        // agents) goes to one host, so a unit's agents stay together; an
        // agent with no matched pane is dealt out on its own.
        let sessions = Array(Set(remote.panes.map(\.session))).sorted()
        func alias(session: String) -> String {
            aliases[(sessions.firstIndex(of: session) ?? 0) % aliases.count]
        }
        // The pane the snapshot itself matched to each agent decides it.
        var unattached = 0
        var agentHost: [String: String] = [:]
        for hosted in snapshot.hostedAgents where hosted.host.local {
            if let pane = hosted.pane {
                agentHost[hosted.agent.agentSessionID] = alias(session: pane.session)
            } else {
                unattached += 1
                agentHost[hosted.agent.agentSessionID] = aliases[unattached % aliases.count]
            }
        }
        let hosts = aliases.map { name in
            TendFleetHost(
                alias: name, local: name == local.alias, sshTarget: name == local.alias ? nil : name,
                mode: local.mode, state: local.state, latencyMS: name == local.alias ? nil : 24,
                error: nil, tendVersion: local.tendVersion, daemonGeneration: local.daemonGeneration,
                labels: local.labels, annotations: local.annotations,
                remote: TendRemoteSnapshot(
                    agents: remote.agents.filter { agentHost[$0.agentSessionID] == name },
                    panes: remote.panes.filter { alias(session: $0.session) == name }
                ),
                capabilities: local.capabilities
            )
        }
        let spread = TendExecutionSnapshot(hosts: hosts + snapshot.hosts.filter { !$0.local })
        let now = Date()
        let agents = FleetBoard.homeAgents(spread, now: now)
        // An all-local board must not pass for a three-host one, and every
        // agent that had its pane still has it.
        #expect(Set(spread.hostedAgents.map(\.host.alias)) == Set(aliases), "the spread left a host without agents")
        #expect(spread.hostedAgents.filter { $0.pane != nil }.count == snapshot.hostedAgents.filter { $0.host.local && $0.pane != nil }.count,
                "the spread lost an agent's pane")
        board.setHosts(spread.hosts.map(\.identity))
        board.setConnected(true)
        board.setWorks(FleetBoard.works(groups: spread.workGroups(pipelineRuns: model.pipelineRuns), agents: agents, now: now))
        return board
    }

    // MARK: - Drawing

    private func capture<V: View>(_ view: V, name: String, scheme: ColorScheme, size: CGSize, fit: Bool = false) async throws {
        let window = OffscreenWindow(view, scheme: scheme, size: size, fit: fit)
        defer { window.close() }
        try await window.settle(seconds: 1.5)
        try write(window.image(), text: window.text(), name: name, scheme: scheme)
    }

    /// With TEND_RENDER_TEXT=1 (the parity audit, scripts/parity-shots),
    /// the screen's accessibility text goes beside its PNG as a .txt: the
    /// labels, values and button titles a semantic comparison reads.
    private static let writesText = environment["TEND_RENDER_TEXT"] == "1"

    private func write(_ rep: NSBitmapImageRep?, text: @autoclosure () -> String? = nil, name: String, scheme: ColorScheme) throws {
        let rep = try #require(rep, "\(name) did not render")
        let png = try #require(rep.representation(using: .png, properties: [:]))
        let base = "\(name)-\(scheme == .dark ? "dark" : "light")-\(language)"
        try png.write(to: directory.appendingPathComponent("\(base).png"))
        if Self.writesText, let text = text() {
            try Data(text.utf8).write(to: directory.appendingPathComponent("\(base).txt"))
        }
    }

    private struct TimedOut: Error, CustomStringConvertible {
        let what: String
        var description: String { "timed out waiting: \(what)" }
    }

    /// Fails the capture (nothing is drawn from a fixture that never came up).
    private func until(_ what: String, timeout: TimeInterval, _ condition: () -> Bool) async throws {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition() {
            guard Date() < deadline else { throw TimedOut(what: what) }
            try await Task.sleep(for: .milliseconds(200))
        }
    }

    /// The layout and tab the capture sets, and the review marks a mounted
    /// Home may migrate or prune.
    private static let preferenceKeys = [
        TendPreferences.homeCardLayoutKey, TendPreferences.settingsTabKey,
        FleetReviewMarks.defaultsKey, FleetReviewMarks.migratedKey,
        TendPreferences.sidebarMaterialKey,
    ]

    /// The host's own persisted values (not the registered defaults, which
    /// `object(forKey:)` would also return), so an absent key stays absent.
    private func savePreferences() -> [String: Any?] {
        let persisted = Bundle.main.bundleIdentifier.flatMap(UserDefaults.standard.persistentDomain(forName:)) ?? [:]
        return Dictionary(uniqueKeysWithValues: Self.preferenceKeys.map { ($0, persisted[$0]) })
    }

    private func restorePreferences(_ saved: [String: Any?]) {
        for (key, value) in saved {
            if let value { UserDefaults.standard.set(value, forKey: key) } else { UserDefaults.standard.removeObject(forKey: key) }
        }
    }
}

/// A borderless window far off every display and ordered behind the others,
/// so SwiftUI lays out scroll views, lazy stacks and sheets as it does on
/// screen without anything coming to the front.
@MainActor
private final class OffscreenWindow {
    let window: NSWindow
    let host: NSView

    init<V: View>(_ view: V, scheme: ColorScheme, size: CGSize, fit: Bool = false) {
        let root = view
            .environment(\.colorScheme, scheme)
            .frame(width: fit ? nil : size.width, height: fit ? nil : size.height)
            .frame(maxWidth: fit ? size.width : nil)
            .background(TendSurfacePalette.workspace(for: scheme))
        let hosting = NSHostingView(rootView: root)
        if fit {
            hosting.frame = CGRect(origin: .zero, size: hosting.fittingSize.width > 0 ? hosting.fittingSize : size)
        } else {
            hosting.frame = CGRect(origin: .zero, size: size)
        }
        host = hosting
        window = NSWindow(contentRect: hosting.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: scheme == .dark ? .darkAqua : .aqua)
        window.isReleasedWhenClosed = false
        window.contentView = hosting
        window.setFrameOrigin(NSPoint(x: -20_000, y: -20_000))
        window.orderBack(nil)
    }

    func settle(seconds: TimeInterval) async throws {
        let deadline = Date().addingTimeInterval(seconds)
        repeat {
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(for: .milliseconds(100))
        } while Date() < deadline
    }

    func image() -> NSBitmapImageRep? {
        Self.draw(host)
    }

    /// The sheet over the window's own background: its material is
    /// translucent and would export with clear pixels.
    func sheetImage() -> NSBitmapImageRep? {
        guard let content = window.attachedSheet?.contentView, let sheet = Self.draw(content),
              let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: sheet.pixelsWide, pixelsHigh: sheet.pixelsHigh,
                                         bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                         colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0),
              let context = NSGraphicsContext(bitmapImageRep: rep) else { return nil }
        // The context draws one unit per pixel; `size` stays the points.
        rep.size = sheet.size
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = context
        let bounds = NSRect(x: 0, y: 0, width: sheet.pixelsWide, height: sheet.pixelsHigh)
        window.appearance?.performAsCurrentDrawingAppearance {
            NSColor.windowBackgroundColor.setFill()
            bounds.fill()
        }
        sheet.draw(in: bounds, from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: true, hints: nil)
        NSGraphicsContext.restoreGraphicsState()
        return rep
    }

    /// The accessibility tree's text, one element a line, indented by depth.
    func text() -> String { Self.text(host) }

    func sheetText() -> String? { window.attachedSheet?.contentView.map { Self.text($0) } }

    private static func text(_ root: NSView) -> String {
        func string(_ value: Any?) -> String? {
            if let value = value as? String { return value }
            if let value = value as? NSAttributedString { return value.string }
            return nil
        }
        var lines: [String] = []
        func walk(_ element: Any, depth: Int) {
            guard depth < 64, lines.count < 5_000 else { return }
            var role = "", parts: [String] = [], children: [Any] = []
            if let element = element as? NSAccessibilityProtocol {
                role = element.accessibilityRole()?.rawValue ?? ""
                for value in [element.accessibilityLabel(), element.accessibilityTitle(), string(element.accessibilityValue())] {
                    if let value, !value.isEmpty, !parts.contains(value) { parts.append(value) }
                }
                children = element.accessibilityChildren() ?? []
            }
            if children.isEmpty, let element = element as? NSObject,
               element.responds(to: #selector(NSObject.accessibilityAttributeValue(_:))) {
                children = (element.accessibilityAttributeValue(.children) as? [Any]) ?? []
                if parts.isEmpty {
                    for attribute in [NSAccessibility.Attribute.description, .title, .value] {
                        if let value = string(element.accessibilityAttributeValue(attribute)), !value.isEmpty, !parts.contains(value) { parts.append(value) }
                    }
                }
            }
            if !parts.isEmpty {
                let line = parts.joined(separator: " | ").replacingOccurrences(of: "\n", with: " ")
                lines.append(String(repeating: "  ", count: depth) + "\(role.replacingOccurrences(of: "AX", with: "")): \(line)")
            }
            for child in children { walk(child, depth: parts.isEmpty ? depth : depth + 1) }
            // An AppKit view's own subviews, where its tree is empty.
            if children.isEmpty, let view = element as? NSView {
                for sub in view.subviews { walk(sub, depth: depth) }
            }
        }
        walk(root, depth: 0)
        return lines.joined(separator: "\n") + "\n"
    }

    func closeSheet() {
        if let sheet = window.attachedSheet { window.endSheet(sheet) }
    }

    /// Presses the first button whose accessibility label or title starts
    /// with `label`, through the accessibility tree as VoiceOver would.
    func press(label: String) -> Bool {
        func get(_ object: NSObject, _ key: String) -> Any? {
            object.responds(to: Selector(key)) ? object.value(forKey: key) : nil
        }
        func find(_ element: Any) -> NSObject? {
            guard let element = element as? NSObject else { return nil }
            let name = (get(element, "accessibilityLabel") as? String) ?? (get(element, "accessibilityTitle") as? String) ?? ""
            if (get(element, "accessibilityRole") as? String) == NSAccessibility.Role.button.rawValue, name.hasPrefix(label) {
                return element
            }
            for child in (get(element, "accessibilityChildren") as? [Any]) ?? [] {
                if let hit = find(child) { return hit }
            }
            return nil
        }
        guard let button = find(host), button.responds(to: Selector("accessibilityPerformPress")) else { return false }
        button.perform(Selector("accessibilityPerformPress"))
        return true
    }

    func close() {
        closeSheet()
        window.orderOut(nil)
        window.close()
    }

    private static func draw(_ view: NSView) -> NSBitmapImageRep? {
        guard let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return nil }
        view.cacheDisplay(in: view.bounds, to: rep)
        return rep
    }
}

@MainActor
@Suite(.serialized)
struct MacUsageGuideRenderTests {
    @Test func guideCanLayOutAtMinimumWidthInBothLanguages() async throws {
        for language in ["en", "ko"] {
            let guide = try MacUsageGuide.load(language: language)
            let first = try #require(guide.lessons.first)
            let practice = try #require(guide.lessons.first { $0.id == "practice" })
            let output = environment["TEND_MAC_GUIDE_RENDER_DIR"]
            let topics = output == nil ? [first.id, practice.id] : guide.lessons.map(\.id)
            var pages = [Data]()
            for topic in topics {
                let scheme: ColorScheme = language == "ko" ? .dark : .light
                let window = OffscreenWindow(
                    MacUsageGuideView(language: language, initialTopic: topic)
                        .environment(\.locale, Locale(identifier: language)),
                    scheme: scheme, size: CGSize(width: 700, height: 530)
                )
                defer { window.close() }
                try await window.settle(seconds: 0.3)
                let image = try #require(window.image())
                #expect(image.pixelsWide >= 700)
                #expect(image.pixelsHigh >= 530)
                let png = try #require(image.representation(using: .png, properties: [:]))
                pages.append(png)
                if let output {
                    let directory = URL(fileURLWithPath: output)
                    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
                    try png.write(to: directory.appendingPathComponent("\(language)-\(topic).png"))
                }
            }
            #expect(pages[0] != pages[1])
        }
    }
}
