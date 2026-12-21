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
        LiveBench.runIfAsked()
        ResizeShots.runIfAsked()
        if let option = arguments.dropFirst().first, ["--prepare-chat-bench", "--bench-chat-large"].contains(option) {
            let launchedAt = ProcessInfo.processInfo.environment["TEND_CHAT_BENCH_LAUNCH"].flatMap(Double.init)
            guard arguments.count > 2 else {
                print("usage: Tend Chat \(option) <fixture-folder>")
                exit(2)
            }
            let folder = URL(fileURLWithPath: arguments[2], isDirectory: true)
            NSApplication.shared.setActivationPolicy(.accessory)
            Task { @MainActor in
                do {
                    if option == "--prepare-chat-bench" {
                        try await ChatPerformanceBench.prepare(in: folder)
                    } else {
                        try await ChatPerformanceBench.run(in: folder, launchedAt: launchedAt)
                    }
                    exit(0)
                } catch {
                    print("chat benchmark failed: \(error)")
                    exit(1)
                }
            }
            NSApplication.shared.run()
        }
        if let index = arguments.firstIndex(of: "--render-icon"), index + 1 < arguments.count {
            let file = URL(fileURLWithPath: arguments[index + 1])
            NSApplication.shared.setActivationPolicy(.accessory)
            Task { @MainActor in
                // `--mac`: the Mac's own icon shape (a rounded tile with a
                // margin and a shadow) instead of a full-bleed square.
                let art: AnyView = arguments.contains("--mac") ? AnyView(MacIconArt()) : AnyView(AppIconArt())
                await capture(art, size: CGSize(width: 1024, height: 1024), name: file.lastPathComponent, folder: file.deletingLastPathComponent(), scale: 1)
                exit(0)
            }
            NSApplication.shared.run()
        }
        if arguments.contains("--bench-chat") {
            NSApplication.shared.setActivationPolicy(.accessory)
            Task { @MainActor in
                await benchChat()
                exit(0)
            }
            NSApplication.shared.run()
        }
        if let index = arguments.firstIndex(of: "--render-audit"), index + 1 < arguments.count {
            let folder = URL(fileURLWithPath: arguments[index + 1], isDirectory: true)
            try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            NSApplication.shared.setActivationPolicy(.accessory)
            Task { @MainActor in
                for scheme in [ColorScheme.light, .dark] {
                    let tag = scheme == .light ? "light" : "dark"
                    await capture(AuditLetters().environment(\.colorScheme, scheme), size: CGSize(width: 900, height: 760), name: "audit-letters-\(tag).png", folder: folder)
                    await capture(AuditShapes().environment(\.colorScheme, scheme), size: CGSize(width: 900, height: 700), name: "audit-shapes-\(tag).png", folder: folder)
                    await capture(AuditFinish().environment(\.colorScheme, scheme), size: CGSize(width: 900, height: 520), name: "audit-finish-\(tag).png", folder: folder)
                }
                exit(0)
            }
            NSApplication.shared.run()
        }
        if arguments.contains("--bench-blobs") {
            benchBlobs()
            exit(0)
        }
        // `--render-large <bench fixture> <folder>`: the chat at fleet size.
        if let index = arguments.firstIndex(of: "--render-large"), index + 2 < arguments.count {
            let fixture = URL(fileURLWithPath: arguments[index + 1], isDirectory: true)
            let folder = URL(fileURLWithPath: arguments[index + 2], isDirectory: true)
            try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            NSApplication.shared.setActivationPolicy(.accessory)
            Task { @MainActor in
                let store = ChatStore(prefs: .ephemeral(), archive: ChatArchive(folder: fixture))
                store.startDemo()
                try? await Task.sleep(for: .seconds(1))
                let phone = CGSize(width: 430, height: 932)
                let rooms = store.rooms
                await capture(RootLike(store: store) { ListOnly() }, size: phone, name: "L1-list.png", folder: folder)
                await capture(RootLike(store: store) { RoomOnly(id: ChatHome.tend) }, size: phone, name: "L2-tend.png", folder: folder)
                await capture(RootLike(store: store) { RoomOnly(id: rooms[5]) }, size: phone, name: "L3-room.png", folder: folder)
                await capture(RootLike(store: store) { ChatHome(selection: rooms[7]) }, size: CGSize(width: 1180, height: 820), name: "L4-wide.png", folder: folder)
                exit(0)
            }
            NSApplication.shared.run()
        }
        // `--render-window <bench fixture> <folder>`: the Mac window with its
        // title bar and toolbar, the list beside a room and folded away.
        if let index = arguments.firstIndex(of: "--render-window"), index + 2 < arguments.count {
            let fixture = URL(fileURLWithPath: arguments[index + 1], isDirectory: true)
            let folder = URL(fileURLWithPath: arguments[index + 2], isDirectory: true)
            try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            NSApplication.shared.setActivationPolicy(.accessory)
            Task { @MainActor in
                let store = ChatStore(prefs: .ephemeral(), archive: ChatArchive(folder: fixture))
                store.startDemo()
                try? await Task.sleep(for: .seconds(1))
                let rooms = store.rooms
                let single = rooms.first { store.crew($0)?.single != nil } ?? rooms[0]
                let wide = CGSize(width: 1180, height: 760), narrow = CGSize(width: 720, height: 760)
                await window(ChatHome(selection: ChatHome.tend), store: store, size: wide, name: "W1-tend.png", folder: folder)
                await window(ChatHome(selection: rooms[0]), store: store, size: wide, name: "W2-session.png", folder: folder)
                await window(ChatHome(selection: single, listHidden: true), store: store, size: narrow, name: "W3-folded-helper.png", folder: folder)
                await window(ChatHome(selection: rooms[0], listHidden: true), store: store, size: narrow, name: "W4-folded-session.png", folder: folder)
                for scheme in [ColorScheme.dark] {
                    await window(ChatHome(selection: rooms[0]).environment(\.colorScheme, scheme), store: store, size: wide, name: "W5-dark.png", folder: folder, dark: true)
                }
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
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let phone = CGSize(width: 430, height: 932)

        // A bulk instruction, a reply by mention, and a new task.
        store.send("@everyone please pull main before you continue")
        store.send("Add a dark mode toggle to Settings")
        try? await Task.sleep(for: .seconds(4.5))
        store.replyTarget = "mini/demo-cache"
        await capture(RootLike(store: store) { ListOnly() }, size: phone, name: "1a-list.png", folder: folder)
        await capture(RootLike(store: store) { RoomOnly(id: ChatHome.tend) }, size: phone, name: "1-main-chat.png", folder: folder)

        if let message = store.messages.first(where: { if case .chooseWhere = $0.kind { true } else { false } }) {
            store.choose("mbp", for: message.id)
        }
        store.replyTarget = nil
        if let ask = store.messages.first(where: { if case .question = $0.kind { true } else { false } }) {
            store.answer("Behind a flag", to: ask.id)
        }
        try? await Task.sleep(for: .seconds(6))
        await capture(RootLike(store: store) { RoomOnly(id: ChatHome.tend) }, size: phone, name: "2-main-after-answers.png", folder: folder)
        await capture(RootLike(store: store) { RoomOnly(id: "mbp#tend") }, size: phone, name: "3-room-migration.png", folder: folder)
        await capture(RootLike(store: store) { RoomOnly(id: "mbp#site") }, size: phone, name: "4-room-browser.png", folder: folder)
        await capture(RootLike(store: store) { RoomOnly(id: "mini#billing-api") }, size: phone, name: "4b-session-room.png", folder: folder)
        // The side panel, beside the chat at Mac and iPad widths.
        let wide = CGSize(width: 1180, height: 820)
        await capture(RootLike(store: store) { ChatHome(selection: ChatHome.tend, inspecting: .computers) }, size: wide, name: "4c-computers.png", folder: folder)
        await capture(RootLike(store: store) { ChatHome(selection: "mini#billing-api", inspecting: .status) }, size: wide, name: "4d-status.png", folder: folder)
        await capture(CrewFaces().environment(store), size: CGSize(width: 520, height: 260), name: "4e-session-faces.png", folder: folder)
        await capture(MoodSheet(), size: CGSize(width: 640, height: 420), name: "0-avatars.png", folder: folder)
        // A message to one helper from Tend's room: first a bubble, then
        // (once it is on its way) a receipt, with the bubble in its room.
        if let helper = store.helpers.first(where: { $0.state == .idle || $0.state == .finished }) {
            store.send("@\(helper.handle) can you add a changelog entry?")
            await capture(RootLike(store: store) { RoomOnly(id: ChatHome.tend) }, size: phone, name: "5a-sending.png", folder: folder)
            try? await Task.sleep(for: .seconds(2))
            await capture(RootLike(store: store) { RoomOnly(id: ChatHome.tend) }, size: phone, name: "5b-settled.png", folder: folder)
            await capture(RootLike(store: store) { RoomOnly(id: helper.roomID) }, size: phone, name: "5c-in-its-room.png", folder: folder)
            await capture(RootLike(store: store) { ListOnly() }, size: phone, name: "5d-list.png", folder: folder)
        }
        store.prefs.avatars = .letters
        await capture(RootLike(store: store) { RoomOnly(id: ChatHome.tend) }, size: phone, name: "6-main-letters.png", folder: folder)
        store.prefs.avatars = .shapes
        await capture(SettingsView().environment(store), size: CGSize(width: 500, height: 1400), name: "7-settings.png", folder: folder)
        await capture(RootLike(store: store) { HelperStyleEditor(helperID: "mbp/demo-migrate") }, size: CGSize(width: 430, height: 1100), name: "8-helper-editor.png", folder: folder)
    }

    /// Time to paint one avatar frame at a few sizes: what every animating
    /// avatar costs, 20–30 times a second.
    private static func benchBlobs() {
        for size in [28.0, 34.0, 48.0, 96.0] {
            for shape in [BlobShape.orb, .clover, .letter] {
                let look = BlobLook(hue: 0.3, shape: shape, letter: "R")
                let frames = 240
                let start = Date()
                for frame in 0..<frames {
                    let renderer = ImageRenderer(content: Canvas { gc, canvas in
                        BlobPainter(look: look, mood: .working, time: Double(frame) / 30).paint(&gc, canvas)
                    }.frame(width: size, height: size))
                    renderer.scale = 2
                    _ = renderer.cgImage
                }
                let ms = Date().timeIntervalSince(start) * 1000 / Double(frames)
                print(String(format: "size %3.0f %-7@ %.2f ms/frame", size, shape.rawValue, ms))
            }
        }
    }

    /// The main chat in a window for a while: how many avatar frames it
    /// paints a second and how much CPU it takes while nothing happens.
    private static func benchChat() async {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        for text in ["What's everyone doing?", "@everyone pull main", "Fix the flaky login test"] { store.send(text) }
        try? await Task.sleep(for: .seconds(8))
        let size = CGSize(width: 430, height: 932)
        let hosting = NSHostingView(rootView: RootLike(store: store) { RoomOnly(id: ChatHome.tend) }.frame(width: size.width, height: size.height))
        let window = NSWindow(contentRect: CGRect(origin: CGPoint(x: 40, y: 40), size: size), styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = hosting
        window.alphaValue = 0.01
        window.ignoresMouseEvents = true
        window.orderFrontRegardless()
        try? await Task.sleep(for: .seconds(2))
        let before = BlobPainter.paints
        let clock = ProcessInfo.processInfo.systemUptime
        let cpu0 = cpuSeconds()
        try? await Task.sleep(for: .seconds(6))
        let elapsed = ProcessInfo.processInfo.systemUptime - clock
        let cpu = (cpuSeconds() - cpu0) / elapsed * 100
        print(String(format: "avatar paints/s: %.0f   cpu: %.1f%%   messages: %d", Double(BlobPainter.paints - before) / elapsed, cpu, store.mainMessages.count))
        window.orderOut(nil)
    }

    private static func cpuSeconds() -> Double {
        var usage = rusage()
        getrusage(RUSAGE_SELF, &usage)
        return Double(usage.ru_utime.tv_sec + usage.ru_stime.tv_sec) + Double(usage.ru_utime.tv_usec + usage.ru_stime.tv_usec) / 1_000_000
    }

    /// A titled window, its toolbar and title from the view (as a scene
    /// would give them), drawn with its frame.
    private static func window(_ view: some View, store: ChatStore, size: CGSize, name: String, folder: URL, dark: Bool = false) async {
        let hosting = NSHostingView(rootView: view.environment(store).environment(\.blobFinish, store.prefs.finish).tint(Theme.accent))
        hosting.sceneBridgingOptions = [.toolbars, .title]
        let window = NSWindow(contentRect: CGRect(x: 60, y: 60, width: size.width, height: size.height),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView], backing: .buffered, defer: false)
        window.toolbarStyle = .unified
        if dark { window.appearance = NSAppearance(named: .darkAqua) }
        window.contentView = hosting
        window.alphaValue = 0.01
        window.orderFrontRegardless()
        try? await Task.sleep(for: .seconds(2))
        guard let frame = window.contentView?.superview else { return }
        frame.layoutSubtreeIfNeeded()
        if let rep = frame.bitmapImageRepForCachingDisplay(in: frame.bounds) {
            frame.cacheDisplay(in: frame.bounds, to: rep)
            try? rep.representation(using: .png, properties: [:])?.write(to: folder.appending(path: name))
            print("wrote \(name)")
        }
        window.orderOut(nil)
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

/// One room as a phone shows it, over the list (Back shows).
private struct RoomOnly: View {
    let id: String
    @State private var inspecting: Inspect?
    var body: some View {
        RoomScreen(id: id, back: {}, open: { _ in }, inspecting: $inspecting, showSettings: {}, showPairing: {}, find: {})
    }
}

/// The list as a phone opens on.
private struct ListOnly: View {
    @State private var selection: String?
    @State private var query = ""
    @State private var onComputer: String?
    @FocusState private var searching: Bool
    var body: some View {
        RoomList(selection: $selection, query: $query, onComputer: $onComputer, searching: $searching,
                 open: { _ in }, inspect: { _ in }, showSettings: {}, showPairing: {})
    }
}

private struct RootLike<Content: View>: View {
    let store: ChatStore
    @ViewBuilder let content: () -> Content
    var body: some View {
        NavigationStack { content() }
            .environment(store)
            .environment(\.blobFinish, store.prefs.finish)
            .tint(Theme.accent)
    }
}

/// The app icon: Tend's blob with two little helpers, on a soft sky.
/// The app icon: Tend's mark, full bleed (the system rounds it).
struct AppIconArt: View {
    var body: some View {
        Canvas { gc, size in TendMark.paint(&gc, size) }
            .frame(width: 1024, height: 1024)
    }
}

/// The Mac icon grid: an 824-point tile, 100 points in, continuous
/// corners, a soft shadow under it.
struct MacIconArt: View {
    var body: some View {
        Canvas { gc, size in TendMark.paint(&gc, size) }
            .frame(width: 824, height: 824)
            .clipShape(RoundedRectangle(cornerRadius: 185, style: .continuous))
            .shadow(color: .black.opacity(0.28), radius: 14, y: 10)
            .frame(width: 1024, height: 1024)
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

/// Every letter and digit, big and small: where the eyes land on each.
private struct AuditLetters: View {
    var body: some View {
        let characters = Array("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789ㄱㄴㄷㄹㅁㅂㅅㅇㅈㅊㅋㅌㅍㅎ").map(String.init)
        VStack(alignment: .leading, spacing: 10) {
            LazyVGrid(columns: Array(repeating: GridItem(.fixed(70)), count: 12), spacing: 6) {
                ForEach(Array(characters.enumerated()), id: \.offset) { index, character in
                    TendBlob(look: BlobLook(hue: BlobLook.hues[index % 11], shape: .letter, letter: character), mood: .calm, size: 64, live: false)
                }
            }
            LazyVGrid(columns: Array(repeating: GridItem(.fixed(34)), count: 25), spacing: 4) {
                ForEach(Array(characters.enumerated()), id: \.offset) { index, character in
                    TendBlob(look: BlobLook(hue: BlobLook.hues[index % 11], shape: .letter, letter: character), mood: index % 3 == 0 ? .done : .calm, size: 30, live: false)
                }
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Theme.canvas)
    }
}

/// Clay and jelly side by side: big, small still, small moving.
private struct AuditFinish: View {
    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            ForEach(BlobFinish.allCases, id: \.self) { finish in
                VStack(alignment: .leading, spacing: 6) {
                    Text(finish.label).font(.rounded(.caption, weight: .bold)).foregroundStyle(.secondary)
                    HStack(alignment: .bottom, spacing: 14) {
                        ForEach(Array(BlobShape.allCases.enumerated()), id: \.offset) { index, shape in
                            TendBlob(look: BlobLook(hue: BlobLook.hues[(index * 2) % 11], shape: shape, letter: "R"), mood: index == 3 ? .done : .calm, size: 96, live: false)
                        }
                        VStack(spacing: 6) {
                            HStack(spacing: 6) {
                                ForEach(0..<4) { index in
                                    TendBlob(look: BlobLook(hue: BlobLook.hues[index * 3], shape: BlobLook.helperShapes[index]), mood: .calm, size: 34, live: false)
                                }
                            }
                            HStack(spacing: 6) {
                                ForEach(0..<4) { index in
                                    Canvas { gc, canvas in
                                        BlobPainter(look: BlobLook(hue: BlobLook.hues[index * 3], shape: BlobLook.helperShapes[index]), mood: .calm, time: 0.7, still: true, finish: finish, rich: false).paint(&gc, canvas)
                                    }
                                    .frame(width: 34, height: 34)
                                }
                            }
                        }
                    }
                    .environment(\.blobFinish, finish)
                }
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Theme.canvas)
    }
}

/// Each shape at every size the app uses, and in every mood.
private struct AuditShapes: View {
    var body: some View {
        let shapes = BlobShape.allCases
        let moods: [BlobMood] = [.calm, .working, .needsYou, .done, .sleeping, .offline]
        VStack(alignment: .leading, spacing: 12) {
            ForEach(Array(shapes.enumerated()), id: \.offset) { row, shape in
                HStack(alignment: .bottom, spacing: 10) {
                    ForEach([18.0, 28, 34, 48, 96], id: \.self) { size in
                        TendBlob(look: BlobLook(hue: BlobLook.hues[(row * 2) % 11], shape: shape, letter: "K"), mood: .calm, size: size, live: false)
                    }
                    Divider().frame(height: 40)
                    ForEach(Array(moods.enumerated()), id: \.offset) { index, mood in
                        TendBlob(look: BlobLook(hue: BlobLook.hues[(row * 2) % 11], shape: shape, letter: "K"), mood: mood, size: 48, phase: Double(index), live: false)
                    }
                }
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Theme.canvas)
    }
}

/// Each room with several helpers, together and apart, for review.
private struct CrewFaces: View {
    @Environment(ChatStore.self) private var store

    var body: some View {
        let crews = store.rooms.compactMap { store.crew($0) }.filter { $0.members.count > 1 }
        VStack(alignment: .leading, spacing: 24) {
            ForEach(crews) { crew in
                HStack(spacing: 36) {
                    CrewFace(crew: crew, size: 56)
                    CrewFace(crew: crew, size: 56, split: true, selected: crew.lead?.id, pieceSize: 44)
                    Text(crew.name).font(.caption)
                }
            }
        }
        .padding(30)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Theme.paper)
    }
}
#endif
