// `Tend Chat --render-resize <folder>` (macOS): opens the real home (the
// demo) in a titled window off screen, resizes it 20 pt at a time as a
// person dragging its edge would, and writes a PNG after each step, named
// with the width asked and the width the window took.
// RESIZE_STEPS: widths and `toggle` (open or close the side panel), comma
// separated; the window opens at the first width. Default
// "1100,700,480,900,toggle,1200". RESIZE_INSPECT=1: open with the panel.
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
            let home = ChatHome(inspecting: inspecting)
                .environment(store)
                .environment(\.blobFinish, store.prefs.finish)
                .tint(Theme.accent)
            let hosting = NSHostingView(rootView: home)
            hosting.sceneBridgingOptions = [.toolbars, .title]
            let window = NSWindow(contentRect: CGRect(x: -30_000, y: -30_000, width: first, height: 700),
                                  styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
                                  backing: .buffered, defer: false)
            window.toolbarStyle = .unified
            window.contentView = hosting
            window.ignoresMouseEvents = true
            window.orderFrontRegardless()
            try? await Task.sleep(for: .seconds(2))
            for (index, step) in steps.enumerated() {
                let name: String
                if step == "toggle" {
                    NotificationCenter.default.post(name: togglePanel, object: nil)
                    try? await Task.sleep(for: .seconds(1.5))
                    name = "\(index + 1)-toggle"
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
                snap(window, folder: folder, name: "\(name) (actual \(Int(window.frame.width))).png")
            }
            exit(0)
        }
        NSApplication.shared.run()
    }

    private static func snap(_ window: NSWindow, folder: URL, name: String) {
        guard let view = window.contentView?.superview else { return }
        view.layoutSubtreeIfNeeded()
        if let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
            view.cacheDisplay(in: view.bounds, to: rep)
            try? rep.representation(using: .png, properties: [:])?.write(to: folder.appending(path: name))
            print("wrote \(name) least=\(Int(window.minSize.width))")
        }
    }
}
#endif
