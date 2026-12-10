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
                .task {
                    if let pairing = Pairing.load() { store.connect(pairing) } else { store.startDemo(intro: true) }
                }
        }
        #if os(macOS)
        .defaultSize(width: 460, height: 760)
        #endif
    }
}

struct RootView: View {
    @State private var path: [String] = []
    @Namespace private var zoom

    var body: some View {
        NavigationStack(path: $path) {
            ChatView(path: $path)
                .navigationDestination(for: String.self) { ThreadView(helperID: $0).zoomDestination($0, in: zoom) }
        }
        .environment(\.zoomNamespace, zoom)
        .tint(Theme.accent)
    }
}
