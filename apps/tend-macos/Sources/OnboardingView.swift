import AppKit
import SwiftUI

// The launch decision, checklist evaluation, and other pure pieces live in
// OnboardingLogic.swift; this file is the Welcome window itself.

/// Attached to the workbench root in `TendApp`: opens What's New after an
/// upgrade (a first launch opens nothing; Home leads), once the workbench has
/// finished its own make-key-and-order-front retries so it lands on top.
struct OnboardingLaunchPresenter: ViewModifier {
    @Environment(\.openWindow) private var openWindow

    func body(content: Content) -> some View {
        content.task {
            guard let presentation = OnboardingLaunch.consumeLaunchPresentation() else { return }
            do {
                try await Task.sleep(for: .milliseconds(800))
            } catch {
                OnboardingLaunch.presentedThisSession = false
                return
            }
            switch presentation {
            case .whatsNew:
                openWindow(id: OnboardingPreferences.whatsNewWindowID)
            }
            NSApp.activate(ignoringOtherApps: true)
        }
    }
}

extension View {
    /// Opens What's New after an upgrade (see `OnboardingPreferences`).
    /// Never fires inside unit tests.
    func presentsOnboardingOnLaunch() -> some View {
        modifier(OnboardingLaunchPresenter())
    }
}

// MARK: - Help › Welcome Guide…

struct OnboardingMenuCommands: Commands {
    var body: some Commands {
        CommandGroup(after: .help) {
            Divider()
            OnboardingWelcomeGuideMenuItem()
        }
    }
}

private struct OnboardingWelcomeGuideMenuItem: View {
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Button("Welcome Guide…") {
            openWindow(id: OnboardingPreferences.windowID)
            NSApp.activate(ignoringOtherApps: true)
        }
        MacUsageGuideButton()
        Button("What's New in Tend") {
            openWindow(id: OnboardingPreferences.whatsNewWindowID)
            NSApp.activate(ignoringOtherApps: true)
        }
    }
}

// MARK: - Steps

/// The one thing Tend is for, then what makes it work: who waits, how you
/// hear of it, and what this Mac still needs. The rest of the app is in the
/// Mac Usage Guide.
enum OnboardingStep: Int, CaseIterable, Identifiable {
    case welcome
    case notifications
    case checklist

    var id: Int { rawValue }
    var next: OnboardingStep? { OnboardingStep(rawValue: rawValue + 1) }
    var previous: OnboardingStep? { OnboardingStep(rawValue: rawValue - 1) }
    var isLast: Bool { next == nil }
}

// MARK: - The Welcome window

struct OnboardingView: View {
    @ObservedObject var model: AppModel
    @Environment(\.colorScheme) private var colorScheme
    @State private var step: OnboardingStep
    @State private var detectedTools: [InstalledTool]?
    @State private var isDetectingTools = false
    @State private var authorization: TendUserNotifications.Authorization?
    @State private var hostWindow: NSWindow?

    /// `initialStep` lets the off-screen capture draw each step; the app
    /// always starts at the welcome page.
    init(model: AppModel, initialStep: OnboardingStep = .welcome) {
        self.model = model
        _step = State(initialValue: initialStep)
    }

    var body: some View {
        VStack(spacing: 0) {
            page
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
                .id(step)
                .transition(.opacity)

            TendTheme.border(colorScheme).frame(height: 1)
            footer
        }
        .frame(minWidth: 760, minHeight: 600)
        .background(TendTheme.editor(colorScheme))
        .background(OnboardingWindowTracker { window in
            // Keep the last known guide window: the tracker also reports nil
            // while the view is being torn down, and a nil here used to make
            // `finish()` close whatever window happened to be key.
            if let window { hostWindow = window }
        })
        .task { await detectTools() }
        .task { await refreshAuthorization() }
        .onReceive(NotificationCenter.default.publisher(for: TendUserNotifications.authorizationAnswered)) { _ in
            Task { await refreshAuthorization() }
        }
        // Coming back from a shell where an install ran: check again without
        // making the operator look for the button.
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.didBecomeKeyNotification)) { note in
            guard let window = note.object as? NSWindow, window === hostWindow else { return }
            Task {
                await refreshAuthorization()
                if step == .checklist { await detectTools() }
            }
        }
    }

    @ViewBuilder
    private var page: some View {
        switch step {
        case .welcome:
            OnboardingScrollPage {
                OnboardingWelcomePage(model: model) { hosted in
                    TendWorkbenchPresenter.present()
                    model.openWaitingAgent(hosted)
                    finish()
                }
            }
        case .notifications:
            OnboardingScrollPage {
                OnboardingNotificationsPage(authorization: authorization) {
                    Task {
                        await TendUserNotifications.shared.requestAuthorization()
                    }
                }
            }
        case .checklist:
            OnboardingChecklistPage(
                model: model,
                detectedTools: detectedTools,
                isDetecting: isDetectingTools,
                recheck: { Task { await detectTools() } }
            )
            .padding(TendSpace.xxl)
        }
    }

    private var footer: some View {
        HStack(spacing: TendSpace.s) {
            OnboardingPageIndicator(current: step)
            Spacer()
            if step.previous != nil {
                Button("Back") { move(to: step.previous) }
                    .buttonStyle(.tendSecondary)
            }
            if step.isLast {
                Button("Open Home") {
                    TendWorkbenchPresenter.present()
                    // Through the tabs: a workbench that was closed restores
                    // the tab it last had in front.
                    model.agentLauncher.pendingEditor = .workBoard
                    finish()
                }
                    .buttonStyle(.tendPrimary)
                    .keyboardShortcut(.defaultAction)
            } else {
                Button("Continue") { move(to: step.next) }
                    .buttonStyle(.tendPrimary)
                    .keyboardShortcut(.defaultAction)
            }
        }
        .padding(.horizontal, TendSpace.xl)
        .padding(.vertical, TendSpace.m)
    }

    private func move(to target: OnboardingStep?) {
        guard let target else { return }
        withAnimation(.easeInOut(duration: 0.18)) { step = target }
    }

    private func finish() {
        // Only ever close the guide itself. Falling back to `NSApp.keyWindow`
        // could close the workbench, which left the app with no window.
        (hostWindow ?? OnboardingPreferences.existingWindow())?.close()
    }

    private func detectTools() async {
        guard !isDetectingTools else { return }
        isDetectingTools = true
        let tools = await InstalledTools.detect(OnboardingChecklist.probedPrograms)
        guard !Task.isCancelled else {
            isDetectingTools = false
            return
        }
        detectedTools = tools
        isDetectingTools = false
    }

    private func refreshAuthorization() async {
        authorization = await TendUserNotifications.shared.authorization()
    }

}

/// A page that scrolls when the window is shorter than its content.
private struct OnboardingScrollPage<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        ScrollView {
            content
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(TendSpace.xxl)
        }
    }
}

private struct OnboardingPageIndicator: View {
    let current: OnboardingStep

    var body: some View {
        HStack(spacing: TendSpace.m) {
            HStack(spacing: TendSpace.s) {
                ForEach(OnboardingStep.allCases) { step in
                    Circle()
                        .fill(step == current ? Color.accentColor : Color.secondary.opacity(0.3))
                        .frame(width: 7, height: 7)
                }
            }
            Text("Step \(current.rawValue + 1) of \(OnboardingStep.allCases.count)")
                .font(TendType.detail)
                .foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
    }
}

/// The page title and its one-line explanation.
private struct OnboardingPageHeader<Detail: View>: View {
    let title: LocalizedStringKey
    @ViewBuilder let detail: Detail

    var body: some View {
        VStack(alignment: .leading, spacing: TendSpace.s) {
            Text(title)
                .font(TendType.page)
            detail
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}

/// Grouped content inside a page: the workbench's flat panel with a hairline
/// edge, in place of a floating material slab.
private struct OnboardingPanel: ViewModifier {
    var padding: CGFloat = 14
    @Environment(\.colorScheme) private var colorScheme

    func body(content: Content) -> some View {
        content
            .padding(padding)
            .background(
                RoundedRectangle(cornerRadius: TendTheme.panelRadius, style: .continuous)
                    .fill(TendTheme.panel(colorScheme))
            )
            .overlay(
                RoundedRectangle(cornerRadius: TendTheme.panelRadius, style: .continuous)
                    .strokeBorder(TendTheme.border(colorScheme), lineWidth: 1)
            )
    }
}

private extension View {
    func onboardingPanel(padding: CGFloat = 14) -> some View {
        modifier(OnboardingPanel(padding: padding))
    }
}

// MARK: - Page 1: Who is waiting

private struct OnboardingWelcomePage: View {
    @ObservedObject var model: AppModel
    let answer: (TendHostedAgent) -> Void

    private var isLoaded: Bool { model.isConnected && model.hasLoadedAgents }

    var body: some View {
        let hosted = isLoaded ? model.hostedAgents : []
        let typable = Set(hosted.filter { FleetBlockerAction.canControl($0, model: model) }.map(\.id))
        let agents = OnboardingAgents(hosted) { typable.contains($0.id) }
        VStack(alignment: .leading, spacing: TendSpace.xxl) {
            HStack(alignment: .center, spacing: TendSpace.l) {
                Image(nsImage: NSApp.applicationIconImage)
                    .resizable()
                    .frame(width: 64, height: 64)
                VStack(alignment: .leading, spacing: TendSpace.s) {
                    Text("See which agent is waiting for you")
                        .font(TendType.page)
                    Text("Tend watches your coding agents and tells you when one stops for an answer.")
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            VStack(alignment: .leading, spacing: TendSpace.m) {
                headline(agents)
                    .font(TendType.section)
                    .fixedSize(horizontal: false, vertical: true)
                ForEach(agents.shown) { hosted in
                    OnboardingWaitingRow(hosted: hosted, canAnswer: typable.contains(hosted.id)) { answer(hosted) }
                }
                if agents.waiting.count > agents.shown.count {
                    Text("\(agents.waiting.count - agents.shown.count) more on Home")
                        .font(TendType.detail)
                        .foregroundStyle(.secondary)
                }
            }

            if agents.shown.contains(where: { typable.contains($0.id) }) {
                Text("Answer opens the agent's own terminal. Reply there as you always do, and it leaves the list.")
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func headline(_ agents: OnboardingAgents) -> Text {
        switch model.connectionState {
        case .failed, .upgradeRequired:
            return Text("Tend cannot list your agents yet. The last page shows what to fix.")
        case .connecting:
            return Text("Looking for your agents…")
        case .connected:
            break
        }
        if !isLoaded { return Text("Looking for your agents…") }
        if !agents.waiting.isEmpty { return Text("Waiting for you now: \(agents.waiting.count)") }
        if agents.running > 0 { return Text("Agents found: \(agents.running). None is waiting for you.") }
        return Text("No agent is listed yet. Start Claude Code or Codex in a tmux pane, or start a task on Home.")
    }
}

private struct OnboardingWaitingRow: View {
    let hosted: TendHostedAgent
    let canAnswer: Bool
    let answer: () -> Void

    var body: some View {
        let work = FleetBoard.work(for: hosted, now: Date())
        HStack(alignment: .center, spacing: TendSpace.m) {
            Image(systemName: "hand.raised.fill")
                .foregroundStyle(.orange)
                .frame(width: 22)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: TendSpace.xs) {
                HStack(spacing: TendSpace.s) {
                    Text(verbatim: work.title)
                        .fontWeight(.medium)
                        .lineLimit(1)
                    if !hosted.host.local {
                        Text(verbatim: hosted.host.alias)
                            .font(TendType.detail)
                            .foregroundStyle(.secondary)
                    }
                }
                Text(verbatim: FleetBoard.question(for: hosted.agent, now: Date()))
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
            Spacer(minLength: 12)
            Button(canAnswer ? "Answer" : "Open Agent", action: answer)
                .buttonStyle(.tendSecondary)
        }
        .onboardingPanel(padding: 12)
    }
}

// MARK: - Page 3: What this Mac still needs

private struct OnboardingChecklistPage: View {
    @ObservedObject var model: AppModel
    let detectedTools: [InstalledTool]?
    let isDetecting: Bool
    let recheck: () -> Void

    private var tmuxTool: InstalledTool? {
        detectedTools?.first { $0.name == "tmux" }
    }

    private var agentTools: [InstalledTool] {
        OnboardingChecklist.agentTools(in: detectedTools)
    }

    private var installs: (tmux: OnboardingInstallCommand?, agents: [OnboardingInstallCommand]) {
        OnboardingChecklist.installCommands(for: detectedTools)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: TendSpace.l) {
            HStack(alignment: .top) {
                OnboardingPageHeader(title: "Check this Mac") {
                    Text("Three things Tend needs. It checks again whenever you come back to this window.")
                }
                Spacer()
                HStack(spacing: TendSpace.s) {
                    if isDetecting {
                        ProgressView()
                            .controlSize(.small)
                    }
                    Button {
                        recheck()
                    } label: {
                        Label("Check Again", systemImage: "arrow.clockwise")
                    }
                    .buttonStyle(.tendSecondary)
                    .controlSize(.small)
                    .disabled(isDetecting)
                }
            }

            ScrollView {
                VStack(spacing: 0) {
                    connectionRow
                    OnboardingDivider()
                    tmuxRow
                    OnboardingDivider()
                    agentsRow
                }
                .onboardingPanel(padding: 0)
                .padding(.horizontal, 1)
            }

            HStack(spacing: TendSpace.s) {
                Text("Teams, other Macs and shortcuts can wait.")
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
                MacUsageGuideButton()
                    .buttonStyle(.link)
            }
        }
    }

    private var connectionRow: some View {
        OnboardingChecklistRow(status: OnboardingChecklist.connectionStatus(model.connectionState)) {
            Text("tendd connection")
        } detail: {
            switch model.connectionState {
            case .connected:
                Text("Connected to the local tendd daemon.")
            case .connecting:
                Text("Connecting to tendd…")
            case let .failed(message):
                Text("Not connected: \(message)")
            case let .upgradeRequired(message):
                Text("tendd needs an upgrade: \(message)")
            }
        } action: {
            if !model.isConnected {
                OnboardingSettingsButton(tab: .advanced)
            }
        }
    }

    private var tmuxRow: some View {
        OnboardingChecklistRow(status: OnboardingChecklist.toolStatus(named: "tmux", in: detectedTools)) {
            Text("tmux")
        } detail: {
            if let tmuxTool {
                OnboardingToolLine(tool: tmuxTool)
            } else if detectedTools == nil {
                Text("Looking for tmux on your PATH…")
            } else {
                VStack(alignment: .leading, spacing: TendSpace.s) {
                    Text("tmux was not found. Install it with Homebrew, then come back to this window.")
                    if let install = installs.tmux {
                        OnboardingCommandLine(model: model, command: install.command)
                    }
                }
            }
        } action: {
            EmptyView()
        }
    }

    private var agentsRow: some View {
        OnboardingChecklistRow(status: OnboardingChecklist.agentsStatus(in: detectedTools)) {
            Text("Agent CLIs")
        } detail: {
            if detectedTools == nil {
                Text("Looking for agent CLIs on your PATH…")
            } else if agentTools.isEmpty {
                VStack(alignment: .leading, spacing: TendSpace.s) {
                    Text("No agent CLI was found. Install at least one, then come back to this window.")
                    ForEach(installs.agents) { install in
                        VStack(alignment: .leading, spacing: TendSpace.xs) {
                            Text(verbatim: install.displayName)
                                .font(TendType.detail.weight(.medium))
                                .foregroundStyle(.primary)
                            OnboardingCommandLine(model: model, command: install.command)
                        }
                    }
                }
            } else {
                VStack(alignment: .leading, spacing: TendSpace.xs) {
                    ForEach(agentTools) { tool in
                        OnboardingAgentToolLine(model: model, tool: tool)
                    }
                }
            }
        } action: {
            EmptyView()
        }
    }
}

private struct OnboardingDivider: View {
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        TendTheme.border(colorScheme)
            .frame(height: 1)
            .padding(.leading, 48)
    }
}

private struct OnboardingChecklistRow<Title: View, Detail: View, Action: View>: View {
    let status: OnboardingCheckStatus
    @ViewBuilder let title: Title
    @ViewBuilder let detail: Detail
    @ViewBuilder let action: Action

    var body: some View {
        HStack(alignment: .top, spacing: TendSpace.m) {
            OnboardingStatusIcon(status: status)
                .font(TendType.icon)
                .frame(width: 22, alignment: .center)
                .padding(.top, 1)
            VStack(alignment: .leading, spacing: TendSpace.xs) {
                title
                    .fontWeight(.medium)
                detail
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 12)
            action
                .controlSize(.small)
        }
        .padding(.horizontal, TendSpace.m)
        .padding(.vertical, TendSpace.m)
    }
}

private struct OnboardingStatusIcon: View {
    let status: OnboardingCheckStatus

    var body: some View {
        Image(systemName: status.systemImage)
            .foregroundStyle(tint)
    }

    private var tint: Color {
        switch status {
        case .ready: .green
        case .attention: .orange
        case .unknown: .secondary
        }
    }
}

/// One detected tool: name, version, and the resolved path as a tooltip.
private struct OnboardingToolLine: View {
    let tool: InstalledTool

    var body: some View {
        HStack(spacing: TendSpace.s) {
            Text(verbatim: tool.name)
                .font(TendType.detail.weight(.medium))
                .foregroundStyle(.primary)
            if let version = tool.version {
                Text(verbatim: version)
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
            } else {
                Text("version unknown")
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
            }
        }
        .help(Text(verbatim: tool.path))
        .lineLimit(1)
    }
}

/// An installed agent CLI, plus a sign-in hint where one can be read
/// reliably from disk (see `OnboardingChecklist.signInStatus`).
private struct OnboardingAgentToolLine: View {
    @ObservedObject var model: AppModel
    let tool: InstalledTool

    private var signIn: OnboardingCheckStatus? {
        OnboardingChecklist.signInStatus(
            program: tool.name,
            home: FileManager.default.homeDirectoryForCurrentUser.path,
            environment: ProcessInfo.processInfo.environment,
            fileExists: { FileManager.default.fileExists(atPath: $0) }
        )
    }

    var body: some View {
        VStack(alignment: .leading, spacing: TendSpace.xs) {
            OnboardingToolLine(tool: tool)
            if signIn == .attention, let login = OnboardingChecklist.signInCommand(program: tool.name) {
                Label("\(login.displayName) has not been signed in on this Mac yet.", systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(.orange)
                OnboardingCommandLine(model: model, command: login.command)
            }
        }
    }
}

/// A shell command with Copy and Run in Shell. Run in Shell opens a new
/// Tend shell tab with the command typed but not run, so the operator sees
/// exactly what will execute and presses Return themselves.
struct OnboardingCommandLine: View {
    @ObservedObject var model: AppModel
    let command: String
    var willOpenShell: (() -> Void)?
    @Environment(\.colorScheme) private var colorScheme
    @State private var copied = false

    var body: some View {
        HStack(spacing: TendSpace.s) {
            Text(verbatim: command)
                .font(TendType.mono)
                .foregroundStyle(.primary)
                .textSelection(.enabled)
                .lineLimit(1)
                .truncationMode(.middle)
                .padding(.horizontal, TendSpace.s)
                .frame(minHeight: 22)
                .background(
                    RoundedRectangle(cornerRadius: TendTheme.controlRadius, style: .continuous)
                        .fill(TendTheme.inputBackground(colorScheme))
                )
                .overlay(
                    RoundedRectangle(cornerRadius: TendTheme.controlRadius, style: .continuous)
                        .strokeBorder(TendTheme.inputBorder(colorScheme), lineWidth: 1)
                )
            Button {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(command, forType: .string)
                copied = true
            } label: {
                if copied {
                    Label("Copied", systemImage: "checkmark")
                } else {
                    Label("Copy", systemImage: "doc.on.doc")
                }
            }
            .buttonStyle(.tendGhost)
            .controlSize(.small)
            .task(id: copied) {
                guard copied else { return }
                try? await Task.sleep(for: .seconds(1.5))
                copied = false
            }
            Button {
                willOpenShell?()
                model.createShell(typing: command)
                TendWorkbenchPresenter.present()
            } label: {
                Label("Run in Shell", systemImage: "terminal")
            }
            .buttonStyle(.tendSecondary)
            .controlSize(.small)
            .disabled(!model.isConnected || model.isCreatingSession)
            .help("Opens a new shell tab with this command typed; press Return there to run it.")
        }
    }
}

/// Opens Settings on the tab that fixes the row: the `openSettings` action on
/// macOS 14, the AppKit selector on 13. A bare `SettingsLink` has no hook to
/// pick the tab first, so it reopened whichever tab was shown last.
private struct OnboardingSettingsButton: View {
    let tab: TendSettingsTab
    var title: LocalizedStringKey = "Open Settings…"

    var body: some View {
        if #available(macOS 14.0, *) {
            OnboardingOpenSettingsButton(tab: tab, title: title)
        } else {
            Button(title) {
                TendSettingsOpener.select(tab)
                TendSettingsOpener.openLegacySettingsWindow()
            }
            .buttonStyle(.tendSecondary)
        }
    }
}

@available(macOS 14.0, *)
private struct OnboardingOpenSettingsButton: View {
    @Environment(\.openSettings) private var openSettings
    let tab: TendSettingsTab
    let title: LocalizedStringKey

    var body: some View {
        Button(title) {
            TendSettingsOpener.select(tab)
            openSettings()
            NSApp.activate(ignoringOtherApps: true)
        }
        .buttonStyle(.tendSecondary)
    }
}

// MARK: - Page 2: Notifications

private struct OnboardingNotificationsPage: View {
    let authorization: TendUserNotifications.Authorization?
    let requestAuthorization: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: TendSpace.xl) {
            OnboardingPageHeader(title: "Know when an agent needs you") {
                Text("Agents run while you do something else. Tend tells you when one of them needs you.")
            }

            VStack(alignment: .leading, spacing: TendSpace.m) {
                Text("Tend notifies you when an agent")
                    .font(TendType.detail.weight(.semibold))
                Label("is waiting for your input or a choice", systemImage: "questionmark.bubble")
                Label("hit an error or is blocked", systemImage: "exclamationmark.octagon")
                Label("finished a turn", systemImage: "checkmark.circle")
                Text("Never for the pane you are looking at. An agent you have not opened since keeps a dot, and the Dock icon counts them.")
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .font(TendType.detail)
            .frame(maxWidth: .infinity, alignment: .leading)
            .onboardingPanel(padding: 16)

            authorizationRow

            HStack(spacing: TendSpace.s) {
                Text("Choose what Tend notifies about in Settings › Notifications.")
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
                OnboardingSettingsButton(tab: .notifications)
                    .controlSize(.small)
            }
        }
    }

    @ViewBuilder
    private var authorizationRow: some View {
        switch authorization {
        case nil:
            ProgressView().controlSize(.small)
        case .notDetermined:
            HStack(spacing: TendSpace.m) {
                Button {
                    requestAuthorization()
                } label: {
                    Label("Allow Notifications", systemImage: "bell.badge")
                }
                .buttonStyle(.tendPrimary)
                Text("macOS asks once; you can change it later in System Settings.")
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
            }
        case .allowed:
            Label("Notifications are allowed.", systemImage: "checkmark.circle.fill")
                .foregroundStyle(.green)
        case .denied:
            HStack(spacing: TendSpace.m) {
                Label("Notifications for Tend are off in System Settings.", systemImage: "bell.slash")
                    .foregroundStyle(.orange)
                Button("Open System Settings") {
                    NSWorkspace.shared.open(TendSystemNotificationPage.url())
                }
                .buttonStyle(.tendSecondary)
            }
        }
    }
}

// MARK: - Window plumbing

/// Reports the hosting NSWindow so the guide can close itself on macOS 13
/// (no `dismissWindow`), and raises the window once it exists so it lands
/// above the workbench, which re-asserts itself right after launch.
struct OnboardingWindowTracker: NSViewRepresentable {
    var identifier = OnboardingPreferences.windowIdentifier
    let onWindowChange: (NSWindow?) -> Void

    func makeNSView(context: Context) -> OnboardingWindowTrackingView {
        let view = OnboardingWindowTrackingView(frame: .zero)
        view.windowIdentifier = identifier
        view.onWindowChange = onWindowChange
        return view
    }

    func updateNSView(_ nsView: OnboardingWindowTrackingView, context: Context) {
        nsView.onWindowChange = onWindowChange
    }
}

final class OnboardingWindowTrackingView: NSView {
    var windowIdentifier = OnboardingPreferences.windowIdentifier
    var onWindowChange: ((NSWindow?) -> Void)?

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if let window {
            window.identifier = NSUserInterfaceItemIdentifier(windowIdentifier)
            window.isRestorable = false
            window.makeKeyAndOrderFront(nil)
        }
        onWindowChange?(window)
    }
}
