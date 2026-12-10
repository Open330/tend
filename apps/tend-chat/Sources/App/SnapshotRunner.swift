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
        if let index = arguments.firstIndex(of: "--render-icon"), index + 1 < arguments.count {
            let file = URL(fileURLWithPath: arguments[index + 1])
            NSApplication.shared.setActivationPolicy(.accessory)
            Task { @MainActor in
                await capture(AppIconArt(), size: CGSize(width: 1024, height: 1024), name: file.lastPathComponent, folder: file.deletingLastPathComponent(), scale: 1)
                exit(0)
            }
            NSApplication.shared.run()
        }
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
        let store = ChatStore(prefs: .ephemeral())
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
        await capture(MoodSheet(), size: CGSize(width: 640, height: 420), name: "0-avatars.png", folder: folder)
        store.prefs.helperRow = .always
        await capture(RootLike(store: store) { ChatView(path: .constant([])) }, size: phone, name: "5-main-row-open.png", folder: folder)
        store.prefs.helperRow = .compact
        store.prefs.avatars = .letters
        await capture(RootLike(store: store) { ChatView(path: .constant([])) }, size: phone, name: "6-main-letters.png", folder: folder)
        store.prefs.avatars = .shapes
        await capture(SettingsView().environment(store), size: CGSize(width: 500, height: 1400), name: "7-settings.png", folder: folder)
        await capture(RootLike(store: store) { HelperStyleEditor(helperID: "mbp/demo-migrate") }, size: CGSize(width: 430, height: 1100), name: "8-helper-editor.png", folder: folder)
    }

    private static func capture(_ view: some View, size: CGSize, name: String, folder: URL, scale: CGFloat? = nil) async {
        let hosting = NSHostingView(rootView: view.frame(width: size.width, height: size.height))
        hosting.frame = CGRect(origin: .zero, size: size)
        let window = NSWindow(contentRect: CGRect(x: -30_000, y: -30_000, width: size.width, height: size.height), styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = hosting
        window.orderFrontRegardless()
        try? await Task.sleep(for: .seconds(1.5))
        hosting.layoutSubtreeIfNeeded()
        if let scale {
            // Exactly size × scale pixels (an icon), whatever the screen.
            let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size.width * scale), pixelsHigh: Int(size.height * scale), bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
            rep.size = size
            hosting.cacheDisplay(in: hosting.bounds, to: rep)
            try? rep.representation(using: .png, properties: [:])?.write(to: folder.appending(path: name))
            print("wrote \(name)")
        } else if let rep = hosting.bitmapImageRepForCachingDisplay(in: hosting.bounds) {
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

/// The app icon: Tend's blob with two little helpers, on a soft sky.
private struct AppIconArt: View {
    var body: some View {
        ZStack {
            LinearGradient(colors: [Color(hue: 0.60, saturation: 0.22, brightness: 1), Color(hue: 0.74, saturation: 0.26, brightness: 0.98)], startPoint: .top, endPoint: .bottom)
            TendBlob(look: .tend, mood: .calm, size: 640).offset(x: -40, y: -10)
            TendBlob(look: BlobLook(hue: 0.08, shape: .tri), mood: .done, size: 260).offset(x: 290, y: 290)
            TendBlob(look: BlobLook(hue: 0.33, shape: .clover), mood: .calm, size: 200).offset(x: -320, y: 320)
        }
        .frame(width: 1024, height: 1024)
        .clipped()
    }
}

private struct MoodSheet: View {
    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            row("geometric", BlobShape.allCases.filter { $0 != .letter }.enumerated().map { (BlobLook(hue: BlobLook.hues[($0.offset * 2) % 11], shape: $0.element), BlobMood.calm, $0.element.rawValue) })
            row("letters", ["A", "C", "M", "R", "S", "8"].enumerated().map { (BlobLook(hue: BlobLook.hues[($0.offset * 2 + 1) % 11], shape: .letter, letter: $0.element), BlobMood.calm, $0.element) })
            row("moods", Array([BlobMood.calm, .working, .needsYou, .done, .sleeping, .offline].enumerated()).map { index, mood in
                (index == 0 ? BlobLook.tend : .seeded("mood-\(index)"), mood, String(describing: mood))
            })
        }
        .padding(20)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.canvas)
    }

    private func row(_ title: String, _ items: [(BlobLook, BlobMood, String)]) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title).font(.rounded(.caption, weight: .bold)).foregroundStyle(.secondary)
            HStack(spacing: 18) {
                ForEach(Array(items.enumerated()), id: \.offset) { index, item in
                    VStack(spacing: 4) {
                        TendBlob(look: item.0, mood: item.1, size: 78, phase: Double(index))
                        Text(item.2).font(.rounded(.caption2, weight: .semibold)).foregroundStyle(.secondary)
                    }
                }
            }
        }
    }
}
#endif
