// `--render-ipad` (iOS, launched in a simulator): draws the real home (the
// demo) at iPad widths, full screen down to Split View and Stage Manager
// sizes, with the size class each width gets, with and without the side
// panel, and writes PNGs to Documents/ipad-shots, then prints
// "ipad-shots done". For checking layouts where no person looks; see
// PERFORMANCE.md.
#if os(iOS)
import SwiftUI
import UIKit

@MainActor
enum IPadShots {
    static var asked: Bool { CommandLine.arguments.contains("--render-ipad") }

    struct Shape {
        let name: String
        let size: CGSize
        let regular: Bool
        let panel: Bool
        /// The width the window opens at before it narrows to `size`, like
        /// a person dragging a Stage Manager window smaller.
        var from: CGFloat? = nil
        /// Opens phone-like (compact, 375 pt) first, like a Split View
        /// third dragged wider.
        var fromCompact = false
        /// Widths (and whether regular) it passes through before `size`,
        /// 2 s each, after its first one.
        var via: [(CGFloat, Bool)] = []
        /// Starts with the list being searched for these words, its field
        /// in use; the search must still hold them when drawn.
        var query: String? = nil
        /// Whether the list must be beside the room when drawn (nil: not
        /// checked): a run whose layout went the other way fails, so a
        /// fold racing the split view shows as a failure, not only a PNG.
        var listShown: Bool? = nil
    }

    /// The list's state as the home last set it (Home's `columns`).
    static var listShown: Bool?
    /// The search's words and whether its field is in use, as the home
    /// last set them.
    static var query: String?
    static var searchFocused: Bool?

    /// iPad Pro 13" sizes: full screen, Split View 2/3, 1/2 and 1/3 in
    /// landscape, and a Stage Manager window.
    static let shapes: [Shape] = [
        Shape(name: "full-landscape", size: CGSize(width: 1376, height: 1032), regular: true, panel: false, listShown: true),
        Shape(name: "full-portrait", size: CGSize(width: 1032, height: 1376), regular: true, panel: false, listShown: true),
        Shape(name: "split-two-thirds", size: CGSize(width: 904, height: 1032), regular: true, panel: false, listShown: true),
        Shape(name: "split-half", size: CGSize(width: 678, height: 1032), regular: true, panel: false, listShown: false),
        Shape(name: "stage-small", size: CGSize(width: 600, height: 800), regular: true, panel: false, listShown: false),
        Shape(name: "split-third", size: CGSize(width: 375, height: 1032), regular: false, panel: false),
        Shape(name: "full-portrait-panel", size: CGSize(width: 1032, height: 1376), regular: true, panel: true, listShown: true),
        Shape(name: "split-half-panel", size: CGSize(width: 678, height: 1032), regular: true, panel: true, listShown: false),
        Shape(name: "stage-shrunk", size: CGSize(width: 600, height: 800), regular: true, panel: false, from: 1032, listShown: false),
        Shape(name: "third-to-half", size: CGSize(width: 678, height: 1032), regular: true, panel: false, from: 375, fromCompact: true, listShown: false),
        // Folded at half, phone-like at a third, then two thirds: the list
        // folded here comes back.
        Shape(name: "half-third-wide", size: CGSize(width: 904, height: 1032), regular: true, panel: false, from: 678, via: [(375, false)], listShown: true),
        // Searching phone-like, then half: the search (its words, even if
        // the field lets go as the window changes) keeps the list in view
        // past the fold's wait, and Tend's room picked beside it leaves
        // the words in place.
        Shape(name: "search-third-to-half", size: CGSize(width: 678, height: 1032), regular: true, panel: false, from: 375, fromCompact: true, query: "api", listShown: true),
    ]

    static func run(in scene: UIWindowScene) async {
        let folder = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0].appending(path: "ipad-shots")
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        try? await Task.sleep(for: .seconds(3))
        var failed: [String] = []
        for shape in shapes {
            listShown = nil
            query = nil
            searchFocused = nil
            var problems: [String] = []
            let home = ChatHome(inspecting: shape.panel ? .computers : nil, query: shape.query ?? "", searching: shape.query != nil)
                .environment(store)
                .tendPreferences(store.prefs)
                .tint(Theme.accent)
            let host = UIHostingController(rootView: home)
            host.traitOverrides.horizontalSizeClass = shape.regular && !shape.fromCompact ? .regular : .compact
            let window = UIWindow(windowScene: scene)
            window.frame = CGRect(origin: .zero, size: CGSize(width: shape.from ?? shape.size.width, height: shape.size.height))
            window.rootViewController = host
            window.isHidden = false
            for (width, regular) in shape.via {
                try? await Task.sleep(for: .seconds(2))
                host.traitOverrides.horizontalSizeClass = regular ? .regular : .compact
                window.frame = CGRect(origin: .zero, size: CGSize(width: width, height: shape.size.height))
            }
            if shape.from != nil {
                try? await Task.sleep(for: .seconds(2))
                // The search must really be going on before the window
                // changes, or the shot shows nothing about it.
                if let words = shape.query, query != words || searchFocused != true {
                    problems.append("search not active before resizing (query \(query.map { "\"\($0)\"" } ?? "unknown"), field \(searchFocused == true ? "in use" : "not in use"))")
                }
                host.traitOverrides.horizontalSizeClass = .regular
                window.frame = CGRect(origin: .zero, size: shape.size)
            }
            // Long enough for the room's own fade-ins (the answer buttons).
            try? await Task.sleep(for: .seconds(5))
            host.view.layoutIfNeeded()
            var drawn = false
            let image = UIGraphicsImageRenderer(bounds: host.view.bounds).image { _ in
                drawn = host.view.drawHierarchy(in: host.view.bounds, afterScreenUpdates: true)
            }
            let name = "\(shape.name)-\(Int(shape.size.width))x\(Int(shape.size.height)).png"
            do {
                guard drawn else { throw CocoaError(.fileWriteUnknown, userInfo: [NSLocalizedDescriptionKey: "not drawn"]) }
                guard let data = image.pngData() else { throw CocoaError(.fileWriteUnknown) }
                try data.write(to: folder.appending(path: name))
                if let expected = shape.listShown, listShown != expected {
                    problems.append("list \(listShown.map { $0 ? "shown" : "folded" } ?? "unknown"), expected \(expected ? "shown" : "folded")")
                }
                if let words = shape.query, query != words {
                    problems.append("search \(query.map { "\"\($0)\"" } ?? "unknown") at the end, expected \"\(words)\"")
                }
                if !problems.isEmpty {
                    print("\(name): \(problems.joined(separator: "; "))")
                    failed.append(name)
                } else {
                    print("wrote \(name)")
                }
            } catch {
                print("could not write \(name): \(error)")
                failed.append(name)
            }
            window.isHidden = true
        }
        // The workflow waits for one of these two lines.
        print(failed.isEmpty ? "ipad-shots done" : "ipad-shots failed: \(failed.joined(separator: ", "))")
    }
}

/// Stands in for the app while `--render-ipad` runs.
struct IPadShotsRunner: View {
    var body: some View {
        Color.clear.task {
            let scene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first
            if let scene { await IPadShots.run(in: scene) } else { print("ipad-shots: no window scene") }
        }
    }
}
#endif
