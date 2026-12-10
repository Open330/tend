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
            RootView()
                .environment(store)
                .tendPreferences(store.prefs)
                .task {
                    Notifier.start { [store] helper in store.openRequest = helper }
                    if let pairing = Pairing.load() { store.connect(pairing) } else { store.startDemo(intro: true) }
                }
        }
        #if os(macOS)
        .defaultSize(width: 460, height: 760)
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

extension View {
    /// What Settings says about haptics, motion and appearance, for every view below.
    func tendPreferences(_ prefs: Preferences) -> some View {
        environment(\.hapticsOn, prefs.haptics)
            .environment(\.calmMotion, prefs.motion == .calm)
            .preferredColorScheme(prefs.appearance.scheme)
    }
}

struct RootView: View {
    @Environment(ChatStore.self) private var store
    @Environment(\.scenePhase) private var phase
    @State private var path: [String] = []
    @Namespace private var zoom

    var body: some View {
        NavigationStack(path: $path) {
            ChatView(path: $path)
                .navigationDestination(for: String.self) { ThreadView(helperID: $0).zoomDestination($0, in: zoom) }
        }
        .environment(\.zoomNamespace, zoom)
        .tint(Theme.accent)
        .onChange(of: store.openRequest) { _, helper in
            guard let helper else { return }
            store.openRequest = nil
            if path.last != helper { path = [helper] }
        }
        // Write the conversation out before the system may end the app.
        .onChange(of: phase) { _, now in
            if now != .active { Task { await store.saveNow() } }
        }
    }
}
