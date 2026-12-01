// The app's shell, as Tend for Mac lays it out: Home first, then the
// hosts, then Settings. iPad gets the Mac's sidebar beside the selected
// screen; iPhone gets them as tabs.
import SwiftUI
import UserNotifications
import UIKit

/// One host's part of Your turn: its heading, what could not be read, and
/// its cards.
struct HostSectionView: View {
    let section: HostQueue
    var filter: TurnFilter = .all

    var body: some View {
        let decisions = PendingDecision.waiting(section)
        VStack(alignment: .leading, spacing: 10) {
            ForEach(section.unavailable, id: \.self) { reason in
                Label(String(localized: "\(section.alias): not everything could be read: \(reason)"), systemImage: "exclamationmark.triangle")
                    .font(TendType.meta)
                    .foregroundStyle(TendInk.secondary)
            }
            if section.queue.truncated {
                Text("\(section.alias): showing the first \(decisions.count); more are waiting.")
                    .font(TendType.meta)
                    .foregroundStyle(TendInk.secondary)
            }
            if section.queue.undecoded > 0 {
                Label(String(localized: "\(section.queue.undecoded) more need you in a form this app cannot show yet. Open the dashboard in a browser, or update the app."), systemImage: "exclamationmark.triangle")
                    .font(TendType.meta)
                    .foregroundStyle(TendPalette.orange)
                    .accessibilityIdentifier("undecoded")
            }
            ForEach(decisions.filter { filter.includes($0.turnCategory) }) { decision in
                DecisionWithChanges(decision: decision)
            }
        }
    }
}

struct DeviceSettingsView: View {
    @Environment(AppModel.self) private var model
    @State private var confirming = false

    var body: some View {
        Form {
            if let pairing = model.pairing {
                Section(String(localized: "Paired with")) {
                    LabeledContent(String(localized: "Dashboard"), value: pairing.origin.display)
                    LabeledContent(String(localized: "This device"), value: pairing.device.name)
                    LabeledContent(String(localized: "Access")) {
                        Text(model.operates ? String(localized: "Decide, hosts and new work") : String(localized: "Decide only"))
                            .accessibilityIdentifier("scopeLabel")
                    }
                }
                Section {
                    Text(model.operates ? Self.operateText : Self.decideText)
                        .font(TendType.meta)
                        .foregroundStyle(TendInk.secondary)
                    if !model.operates {
                        HostsAndWorkRequest()
                    }
                }
                NotificationSettings()
                if let problem = model.signOutProblem {
                    Section {
                        Label(problem, systemImage: "exclamationmark.triangle")
                            .foregroundStyle(TendPalette.red)
                            .accessibilityIdentifier("signOutProblem")
                        Button(String(localized: "Forget this device here only"), role: .destructive) {
                            model.forgetLocally()
                        }
                        .accessibilityIdentifier("forgetLocally")
                    } footer: {
                        Text("Then remove it under access ▸ Devices on the dashboard; until then, its key keeps working there.")
                    }
                }
                Section {
                    Button(String(localized: "Sign out"), role: .destructive) { confirming = true }
                        .accessibilityIdentifier("signOut")
                        .confirmationDialog(String(localized: "Unpair this device?"), isPresented: $confirming) {
                            Button(String(localized: "Sign out"), role: .destructive) {
                                Task { await model.signOut() }
                            }
                        } message: {
                            Text("The dashboard forgets this device's key. To use it again, pair it again.")
                        }
                }
            }
        }
        .scrollContentBackground(.hidden)
        .background(TendSurface.panel)
        .navigationTitle(String(localized: "Settings"))
    }

    private static let decideText = String(localized: "This device's key can read and answer what needs you on every host the dashboard covers, and nothing else. It stops working after 30 days unused, 90 days after pairing, or when removed under access ▸ Devices.")
    private static let operateText = String(localized: "This device's key can also see every host and agent, read their recent output, and start new work, which runs agents on your hosts. Starting work asks for Face ID or your passcode. It stops working after 30 days unused, 90 days after pairing, or when removed or limited to deciding under access ▸ Devices.")
}

enum SidebarItem: Hashable {
    case home, explore, host(String), settings
}

struct RootView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.scenePhase) private var scenePhase
    @State private var selection: SidebarItem? = .home
    @State private var tab = 0
    /// Home's navigation (iPhone tab, iPad detail), so a notification can
    /// close whatever detail covers it.
    @State private var homePath = NavigationPath()

    var body: some View {
        Group {
            if model.pairing == nil {
                PairingView()
            } else if sizeClass == .regular {
                split
            } else {
                tabs
            }
        }
        // iPad: the detail column's stack belongs to what the sidebar shows.
        .onChange(of: selection) { homePath = NavigationPath() }
        // A notification's item: Home, with nothing on top of it.
        .onChange(of: model.showHome) {
            tab = 0
            selection = .home
            homePath = NavigationPath()
        }
        // Re-read when the app comes forward, and every 10 s while it is.
        .task(id: TaskKey(paired: model.pairing != nil, active: scenePhase == .active)) {
            guard model.pairing != nil, scenePhase == .active else { return }
            await model.refreshDevice()
            await model.refreshHistory()
            var round = 0
            while !Task.isCancelled {
                await model.refresh()
                round += 1
                if round % 6 == 0 { await model.refreshHistory() }
                try? await Task.sleep(nanoseconds: 10_000_000_000)
            }
        }
    }

    private struct TaskKey: Hashable {
        let paired: Bool
        let active: Bool
    }

    private var tabs: some View {
        TabView(selection: $tab) {
            NavigationStack(path: $homePath) {
                HomeView().withAgentDestinations()
            }
            .tabItem { Label(String(localized: "Home"), systemImage: "house") }
            .badge(model.badgeLabel.map { Text(verbatim: $0) })
            .tag(0)
            NavigationStack {
                HostsView().withAgentDestinations()
            }
            .tabItem { Label(String(localized: "Explore"), systemImage: "sidebar.left") }
            .tag(1)
            NavigationStack { DeviceSettingsView() }
                .tabItem { Label(String(localized: "Settings"), systemImage: "gearshape") }
                .tag(2)
        }
    }

    private var split: some View {
        NavigationSplitView {
            List(selection: $selection) {
                Label(String(localized: "Home"), systemImage: "house")
                    .badge(model.badgeLabel.map { Text(verbatim: $0) })
                    .tag(SidebarItem.home)
                    .accessibilityIdentifier("sidebarHome")
                Label(String(localized: "Explore"), systemImage: "sidebar.left")
                    .tag(SidebarItem.explore)
                    .accessibilityIdentifier("sidebarExplore")
                Section(String(localized: "Watch")) {
                    if let fleet = model.visibleFleet {
                        ForEach(fleet.ordered) { host in
                            HostRow(host: host)
                                .accessibilityIdentifier("sidebarHost")
                                .tag(SidebarItem.host(host.alias))
                        }
                    } else {
                        ForEach(model.hosts) { section in
                            HStack(spacing: 10) {
                                HostBadge(alias: section.alias, local: section.local, state: section.unavailable.isEmpty ? "online" : "degraded", size: 24)
                                Text(verbatim: section.alias)
                            }
                            .badge(PendingDecision.waiting(section).count)
                        }
                    }
                }
                Label(String(localized: "Settings"), systemImage: "gearshape")
                    .tag(SidebarItem.settings)
                    .accessibilityIdentifier("sidebarSettings")
            }
            .scrollContentBackground(.hidden)
            .background(TendSurface.sideBar)
            .navigationTitle("Tend")
        } detail: {
            NavigationStack(path: $homePath) {
                switch selection ?? .home {
                case .home: HomeView().withAgentDestinations()
                case .explore: HostsView().withAgentDestinations()
                case .host(let alias): HostDetailView(alias: alias).withAgentDestinations()
                case .settings: DeviceSettingsView()
                }
            }
        }
        .navigationSplitViewStyle(.prominentDetail)
    }
}

@main
struct TendApp: App {
    @UIApplicationDelegateAdaptor(PushDelegate.self) private var delegate
    private var model: AppModel { delegate.model }

    var body: some Scene {
        WindowGroup {
            // As the host of the unit tests the app shows nothing and polls
            // nothing: its own reads would hit the tests' stubs and race them
            // for the Keychain. (UI tests launch the app separately, without
            // this variable.)
            if ProcessInfo.processInfo.environment["XCTestConfigurationFilePath"] != nil {
                Color.clear
            } else {
                // The delegate is an ObservableObject, so SwiftUI puts it in
                // the environment itself (`@EnvironmentObject`).
                RootView()
                    .environment(model)
                    // The icon says Your turn's number, as the tab and every
                    // other client do (COUNTS.md); tendd's pushes carry the
                    // same number, and the app sets it from its own read
                    // too, since APNs may drop or reorder updates.
                    .onChange(of: model.badgeCount) { _, count in
                        if model.notificationsWanted {
                            UNUserNotificationCenter.current().setBadgeCount(count)
                        }
                    }
            }
        }
    }
}

extension TendDecisionHistory {
    /// Every source was read in full and every entry decoded.
    var isComplete: Bool { !truncated && unavailable.isEmpty && undecoded == 0 }
}
