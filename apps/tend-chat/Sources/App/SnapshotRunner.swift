// `Tend Chat --render-snapshots <folder>` (macOS): plays a short demo
// conversation and writes PNGs of the main chat, two threads and the blob
// moods, then quits. No window shows on screen and no permission is needed:
// each view is drawn by the app itself (cacheDisplay), for review and docs.
#if os(macOS)
import AppKit
import SwiftUI

@MainActor
enum SnapshotRunner {
    static func runIfAsked() {
        let arguments = CommandLine.arguments
        guard let index = arguments.firstIndex(of: "--render-snapshots"), index + 1 < arguments.count else { return }
        let folder = URL(fileURLWithPath: arguments[index + 1], isDirectory: true)
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        NSApplication.shared.setActivationPolicy(.accessory)
        Task { @MainActor in
            await render(into: folder)
            exit(0)
        }
        NSApplication.shared.run()
    }

    private static func render(into folder: URL) async {
        let store = ChatStore()
        store.startDemo()
        let phone = CGSize(width: 430, height: 932)

        // A bulk instruction, a reply by mention, and a new task.
        store.send("@everyone please pull main before you continue")
        store.send("Add a dark mode toggle to Settings")
        try? await Task.sleep(for: .seconds(4.5))
        store.replyTarget = "mini/demo-cache"
        await capture(RootLike(store: store) { ChatView(path: .constant([])) }, size: phone, name: "1-main-chat.png", folder: folder)

        if let message = store.messages.first(where: { if case .chooseWhere = $0.kind { true } else { false } }) {
            store.choose("mbp", for: message.id)
        }
        store.replyTarget = nil
        if let ask = store.messages.first(where: { if case .question = $0.kind { true } else { false } }) {
            store.answer("Behind a flag", to: ask.id)
        }
        try? await Task.sleep(for: .seconds(6))
        await capture(RootLike(store: store) { ChatView(path: .constant([])) }, size: phone, name: "2-main-after-answers.png", folder: folder)
        await capture(RootLike(store: store) { ThreadView(helperID: "mbp/demo-migrate") }, size: phone, name: "3-thread-migration.png", folder: folder)
        await capture(RootLike(store: store) { ThreadView(helperID: "mbp/demo-hero") }, size: phone, name: "4-thread-browser.png", folder: folder)
        await capture(MoodSheet(), size: CGSize(width: 560, height: 170), name: "0-blob-moods.png", folder: folder)
    }

    private static func capture(_ view: some View, size: CGSize, name: String, folder: URL) async {
        let hosting = NSHostingView(rootView: view.frame(width: size.width, height: size.height))
        hosting.frame = CGRect(origin: .zero, size: size)
        let window = NSWindow(contentRect: CGRect(x: -30_000, y: -30_000, width: size.width, height: size.height), styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = hosting
        window.orderFrontRegardless()
        try? await Task.sleep(for: .seconds(1.5))
        hosting.layoutSubtreeIfNeeded()
        if let rep = hosting.bitmapImageRepForCachingDisplay(in: hosting.bounds) {
            hosting.cacheDisplay(in: hosting.bounds, to: rep)
            try? rep.representation(using: .png, properties: [:])?.write(to: folder.appending(path: name))
            print("wrote \(name)")
        }
        window.orderOut(nil)
    }
}

private struct RootLike<Content: View>: View {
    let store: ChatStore
    @ViewBuilder let content: () -> Content
    var body: some View {
        NavigationStack { content() }
            .environment(store)
            .tint(Theme.accent)
    }
}

private struct MoodSheet: View {
    var body: some View {
        HStack(spacing: 18) {
            ForEach(Array([BlobMood.calm, .working, .needsYou, .done, .sleeping, .offline].enumerated()), id: \.offset) { index, mood in
                VStack(spacing: 6) {
                    TendBlob(look: index == 0 ? .tend : .seeded("mood-\(index)"), mood: mood, size: 70, phase: Double(index))
                    Text(String(describing: mood)).font(.rounded(.caption, weight: .semibold)).foregroundStyle(.secondary)
                }
            }
        }
        .padding(20)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.canvas)
    }
}
#endif
