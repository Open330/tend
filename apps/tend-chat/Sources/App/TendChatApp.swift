import SwiftUI

@main
struct TendChatApp: App {
    @State private var store = ChatStore()

    init() {
        #if os(macOS)
        SnapshotRunner.runIfAsked()
        #endif
    }

    var body: some Scene {
        WindowGroup {
            #if os(iOS)
            if IPadShots.asked {
                IPadShotsRunner()
            } else {
                home
            }
            #else
            home
            #endif
        }
        .commands { RoomCommands() }
        #if os(macOS)
        .defaultSize(width: 980, height: 760)
        #endif
        #if os(macOS)
        Settings {
            SettingsView()
                .environment(store)
                .tendPreferences(store.prefs)
        }
        #endif
    }
}

extension TendChatApp {
    private var home: some View {
        RootView()
            .environment(store)
            .tendPreferences(store.prefs)
            .task {
                // Hosting unit tests: no notifications, no keychain (the
                // real pairing's read can block the run), no chat at all.
                if Self.hostingUnitTests { return }
                Notifier.start { [store] helper in store.openRequest = helper }
                if let pairing = Pairing.load() { store.connect(pairing) } else { store.startDemo(intro: true) }
            }
    }

    /// Launched by `xcodebuild test` as the tests' host app.
    static var hostingUnitTests: Bool {
        ProcessInfo.processInfo.environment["XCTestConfigurationFilePath"] != nil
            || NSClassFromString("XCTestCase") != nil
    }
}

extension View {
    /// What Settings says about haptics, motion and appearance, for every view below.
    func tendPreferences(_ prefs: Preferences) -> some View {
        environment(\.hapticsOn, prefs.haptics)
            .environment(\.calmMotion, prefs.motion == .calm)
            .environment(\.blobFinish, prefs.finish)
            .preferredColorScheme(prefs.appearance.scheme)
    }
}

struct RootView: View {
    @Environment(ChatStore.self) private var store
    @Environment(\.scenePhase) private var phase

    var body: some View {
        // The home answers store.openRequest itself (notification taps).
        ChatHome()
        .tint(Theme.accent)
        // Write the conversation out before the system may end the app.
        .onChange(of: phase) { _, now in
            if now != .active { Task { await store.saveNow() } }
            #if os(iOS)
            store.onScreen = now == .active
            #endif
        }

    }
}
