// `Tend Chat --render-resize <folder>` (macOS): opens the real home (the
// demo) in a titled window off screen, resizes it 20 pt at a time as a
// person dragging its edge would, and writes a PNG after each step, named
// with the width asked and the width the window took.
// RESIZE_STEPS: widths and `toggle` (open or close the side panel), comma
// separated, and `hN` for a height of N; the window opens at the first
// width. Default "1100,700,480,900,toggle,1200". RESIZE_INSPECT=1: open
// with the panel. RESIZE_ONSCREEN=1: the window sits on screen, all but
// transparent and letting clicks through (AppKit lists draw only there).
#if os(macOS)
import AppKit
import SwiftUI

@MainActor
enum ResizeShots {
    static let togglePanel = Notification.Name("ResizeShots.togglePanel")

    static func runIfAsked() {
        let arguments = CommandLine.arguments
        guard let i = arguments.firstIndex(of: "--render-resize"), i + 1 < arguments.count else { return }
        let folder = URL(fileURLWithPath: arguments[i + 1], isDirectory: true)
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let environment = ProcessInfo.processInfo.environment
        let steps = (environment["RESIZE_STEPS"] ?? "1100,700,480,900,toggle,1200").split(separator: ",").map(String.init)
        let first = steps.lazy.compactMap(Double.init).first ?? 1100
        let inspecting: Inspect? = environment["RESIZE_INSPECT"] == "1" ? .computers : nil
        NSApplication.shared.setActivationPolicy(.accessory)
        Task { @MainActor in
            let store = ChatStore(prefs: .ephemeral(), archive: nil)
            store.startDemo()
            try? await Task.sleep(for: .seconds(3))
            // The room list alone at its narrowest and usual widths (in the
            // window its rows do not show in a picture).
            for width in [250.0, 300.0] {
                let list = ListAlone().environment(store).environment(\.blobFinish, store.prefs.finish).tint(Theme.accent)
                let hosting = NSHostingView(rootView: list.frame(width: width, height: 640))
                hosting.frame = CGRect(x: 0, y: 0, width: width, height: 640)
                let alone = NSWindow(contentRect: CGRect(x: -30_000, y: -30_000, width: width, height: 640),
                                     styleMask: [.borderless], backing: .buffered, defer: false)
                alone.contentView = hosting
                alone.orderFrontRegardless()
                try? await Task.sleep(for: .seconds(1.5))
                hosting.layoutSubtreeIfNeeded()
                if let rep = hosting.bitmapImageRepForCachingDisplay(in: hosting.bounds) {
                    hosting.cacheDisplay(in: hosting.bounds, to: rep)
                    let name = "list-\(Int(width)).png"
                    try? rep.representation(using: .png, properties: [:])?.write(to: folder.appending(path: name))
                    print("wrote \(name)")
                }
                alone.orderOut(nil)
            }
            let home = ChatHome(inspecting: inspecting)
                .environment(store)
                .environment(\.blobFinish, store.prefs.finish)
                .tint(Theme.accent)
            let hosting = NSHostingView(rootView: home)
            hosting.sceneBridgingOptions = [.toolbars, .title]
            let onScreen = environment["RESIZE_ONSCREEN"] == "1"
            let origin: CGFloat = onScreen ? 60 : -30_000
            let window = NSWindow(contentRect: CGRect(x: origin, y: origin, width: first, height: 700),
                                  styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
                                  backing: .buffered, defer: false)
            window.toolbarStyle = .unified
            window.contentView = hosting
            window.ignoresMouseEvents = true
            if onScreen { window.alphaValue = 0.01 }
            window.orderFrontRegardless()
            try? await Task.sleep(for: .seconds(2))
            for (index, step) in steps.enumerated() {
                let name: String
                if step == "toggle" {
                    NotificationCenter.default.post(name: togglePanel, object: nil)
                    try? await Task.sleep(for: .seconds(1.5))
                    name = "\(index + 1)-toggle"
                } else if step.hasPrefix("h"), let height = Double(step.dropFirst()) {
                    var frame = window.frame
                    frame.origin.y += frame.height - height
                    frame.size.height = height
                    window.setFrame(frame, display: true)
                    try? await Task.sleep(for: .seconds(1))
                    name = "\(index + 1)-h\(Int(height))"
                } else if let width = Double(step) {
                    // A drag keeps pulling while the window holds still; how
                    // long it held is printed (a stall a person would feel).
                    var held = 0
                    while abs(window.frame.width - width) > 1, held < 100 {
                        var frame = window.frame
                        frame.size.width += max(-20, min(20, width - frame.width))
                        window.setFrame(frame, display: true)
                        try? await Task.sleep(for: .milliseconds(30))
                        held = abs(window.frame.width - frame.width) > 1 ? held + 1 : 0
                        if held == 1 { print("held at \(Int(window.frame.width)) (least \(Int(window.minSize.width)))") }
                    }
                    if held > 1 { print("held \(held * 30) ms") }
                    try? await Task.sleep(for: .seconds(1))
                    name = "\(index + 1)-w\(Int(width))"
                } else {
                    continue
                }
                snap(window, folder: folder, name: "\(name) (actual \(Int(window.frame.width))x\(Int(window.frame.height))).png")
            }
            exit(0)
        }
        NSApplication.shared.run()
    }

    private struct ListAlone: View {
        @State private var selection: String? = ChatHome.tend
        @State private var query = ""
        @State private var onComputer: String?
        @FocusState private var searching: Bool

        var body: some View {
            RoomList(selection: $selection, query: $query, onComputer: $onComputer, searching: $searching,
                     open: { _ in }, inspect: { _ in }, showSettings: {}, showPairing: {})
        }
    }

    private static func snap(_ window: NSWindow, folder: URL, name: String) {
        guard let view = window.contentView?.superview else { return }
        view.layoutSubtreeIfNeeded()
        if let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
            view.cacheDisplay(in: view.bounds, to: rep)
            try? rep.representation(using: .png, properties: [:])?.write(to: folder.appending(path: name))
            print("wrote \(name) least=\(Int(window.minSize.width))\(lists(in: view))")
        }
    }

    /// The window's lists (the room list): rows and how wide they show, as
    /// a check where the picture leaves them out (cacheDisplay skips them).
    private static func lists(in view: NSView) -> String {
        var found: [String] = []
        func walk(_ view: NSView) {
            if let table = view as? NSTableView, !table.isHiddenOrHasHiddenAncestor {
                let visible = table.rows(in: table.visibleRect)
                let width = Int(table.enclosingScrollView?.frame.width ?? table.frame.width)
                found.append("list \(table.numberOfRows) rows, \(visible.length) in view, \(width) pt wide")
            }
            view.subviews.forEach(walk)
        }
        walk(view)
        return found.isEmpty ? " no list shown" : " " + found.joined(separator: "; ")
    }
}
#endif
