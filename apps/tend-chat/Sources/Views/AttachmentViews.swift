// Things a message carries, shown in place: link cards (title and picture
// fetched with LinkPresentation), pull requests, artifacts, pictures, a
// helper's terminal, and the browser it drives. Tapping one opens it in an
// in-app preview, never the browser first.
import LinkPresentation
import SwiftUI
import WebKit

struct AttachmentView: View {
    let attachment: Attachment
    var compact = false
    /// In the side panel: as wide as it is, no way to open it bigger.
    var wide = false
    @Environment(ChatStore.self) private var store
    @Environment(\.inspect) private var inspect
    @State private var preview: URL?

    var body: some View {
        #if os(macOS)
        let _ = ChatPerformanceBench.count("AttachmentView.body")
        #endif
        Group {
            switch attachment.kind {
            case .link(let url):
                LinkCard(url: url).onTapGesture { preview = url }
            case .artifact(let url):
                LinkCard(url: url, badge: ("doc.richtext", String(localized: "Artifact"))).onTapGesture { preview = url }
            case .pullRequest(let url, let repo, let number):
                PullRequestCard(repo: repo, number: number).onTapGesture { preview = url }
            case .image(let url):
                AsyncImage(url: url) { image in
                    image.resizable().scaledToFit()
                } placeholder: {
                    RoundedRectangle(cornerRadius: 14).fill(Theme.hairline).frame(height: 160)
                }
                .clipShape(RoundedRectangle(cornerRadius: 14))
                .onTapGesture { preview = url }
            case .terminal(_, let text, let at):
                TerminalCard(text: text, at: at, compact: compact)
            case .browser(let helperID, let page, let title, let at):
                BrowserCard(helper: store.helper(helperID), page: page, title: title, at: at, live: !store.isDemo)
            }
        }
        .frame(maxWidth: wide ? .infinity : 360, alignment: .leading)
        .overlay(alignment: .topTrailing) {
            if !wide, opensBigger {
                Button { inspect(.attachment(attachment)) } label: {
                    Image(systemName: "arrow.up.left.and.arrow.down.right")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(.secondary)
                        .frame(width: 24, height: 24)
                        .background(.regularMaterial, in: Circle())
                }
                .buttonStyle(.plain)
                .padding(6)
                .help("Open beside the chat")
                .accessibilityLabel("Open beside the chat")
            }
        }
        .sheet(item: $preview) { url in
            WebPreview(url: url)
        }
    }

    /// Screens and pictures: worth more room than a message gives them.
    private var opensBigger: Bool {
        switch attachment.kind {
        case .terminal, .browser, .image: true
        default: false
        }
    }
}

extension Attachment {
    /// A terminal or a browser screen: big, and best looked at beside the
    /// conversation.
    var opensBeside: Bool {
        switch kind {
        case .terminal, .browser: true
        default: false
        }
    }
}

/// A terminal or screen in a room, folded to one line: tap to see it in
/// the side panel.
struct AttachmentChip: View {
    let attachment: Attachment
    let look: BlobLook
    @Environment(\.inspect) private var inspect

    var body: some View {
        let tint = Theme.tint(look)
        Button { inspect(.attachment(attachment)) } label: {
            HStack(spacing: 6) {
                Image(systemName: symbol).font(.system(size: 11, weight: .bold))
                Text(title).font(.rounded(.caption, weight: .semibold)).lineLimit(1)
                if let at {
                    Text(shortAge(at)).font(.caption2).foregroundStyle(.secondary)
                }
                Image(systemName: "sidebar.right").font(.system(size: 10, weight: .bold)).foregroundStyle(.secondary)
            }
            .foregroundStyle(tint)
            .padding(.horizontal, 10).padding(.vertical, 6)
            .background(tint.opacity(0.1), in: Capsule())
            .overlay(Capsule().stroke(tint.opacity(0.2)))
            .contentShape(Capsule())
        }
        .buttonStyle(Squishy())
        .help("Open beside the chat")
        .accessibilityHint("Opens it beside the chat")
    }

    private var symbol: String {
        if case .browser = attachment.kind { return "safari" }
        return "terminal"
    }

    private var title: String {
        switch attachment.kind {
        case .browser(_, let page, let title, _): title.isEmpty ? (page?.host() ?? String(localized: "Browser")) : title
        default: String(localized: "Terminal")
        }
    }

    private var at: Date? {
        switch attachment.kind {
        case .terminal(_, _, let at): at
        case .browser(_, _, _, let at): at
        default: nil
        }
    }
}

extension URL: @retroactive Identifiable {
    public var id: String { absoluteString }
}

// MARK: Link cards

/// Metadata for a link, fetched once per address per launch.
@MainActor
final class LinkMetadataCache {
    static let shared = LinkMetadataCache()
    private var cache: [URL: LinkSummary] = [:]

    func summary(_ url: URL) async -> LinkSummary {
        if let hit = cache[url] { return hit }
        var summary = LinkSummary(title: nil, image: nil)
        // Demo addresses do not resolve; do not wait on them.
        if url.host() != "localhost", !url.absoluteString.contains("cache-warmup-bench"), !url.absoluteString.contains("storage-rollout") {
            let provider = LPMetadataProvider()
            provider.timeout = 6
            if let metadata = try? await provider.startFetchingMetadata(for: url) {
                summary.title = metadata.title
                if let imageProvider = metadata.imageProvider {
                    summary.image = await Self.image(imageProvider)
                }
            }
        }
        cache[url] = summary
        return summary
    }

    private static func image(_ provider: NSItemProvider) async -> Image? {
        await withCheckedContinuation { continuation in
            #if canImport(UIKit)
            provider.loadObject(ofClass: UIImage.self) { object, _ in
                continuation.resume(returning: (object as? UIImage).map { Image(uiImage: $0) })
            }
            #else
            provider.loadObject(ofClass: NSImage.self) { object, _ in
                continuation.resume(returning: (object as? NSImage).map { Image(nsImage: $0) })
            }
            #endif
        }
    }
}

struct LinkSummary: @unchecked Sendable {
    var title: String?
    var image: Image?
}

struct LinkCard: View {
    let url: URL
    var badge: (symbol: String, label: String)?
    @State private var summary: LinkSummary?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let image = summary?.image {
                image.resizable().scaledToFill().frame(height: 120).clipped()
            }
            HStack(spacing: 10) {
                Image(systemName: badge?.symbol ?? "link")
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                    .frame(width: 30, height: 30)
                    .background(Theme.accent.opacity(0.12), in: RoundedRectangle(cornerRadius: 8))
                VStack(alignment: .leading, spacing: 2) {
                    Text(summary?.title ?? fallbackTitle)
                        .font(.rounded(.subheadline, weight: .semibold))
                        .lineLimit(2)
                    Text(badge.map { "\($0.label) · \(url.host() ?? "")" } ?? (url.host() ?? url.absoluteString))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
                Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(.tertiary)
            }
            .padding(10)
        }
        .background(Theme.bubble, in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).stroke(Theme.hairline))
        .contentShape(RoundedRectangle(cornerRadius: 14))
        .task(id: url) { summary = await LinkMetadataCache.shared.summary(url) }
    }

    private var fallbackTitle: String {
        let last = url.lastPathComponent
        return last.isEmpty || last == "/" ? (url.host() ?? url.absoluteString) : last.replacingOccurrences(of: "-", with: " ").capitalized
    }
}

struct PullRequestCard: View {
    let repo: String
    let number: Int

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "arrow.triangle.pull")
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(.white)
                .frame(width: 30, height: 30)
                .background(Color.green.gradient, in: RoundedRectangle(cornerRadius: 8))
            VStack(alignment: .leading, spacing: 2) {
                Text("Pull request #\(number)").font(.rounded(.subheadline, weight: .semibold))
                Text(repo).font(.caption).foregroundStyle(.secondary)
            }
            Spacer(minLength: 0)
            Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(.tertiary)
        }
        .padding(10)
        .background(Theme.bubble, in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).stroke(Theme.hairline))
        .contentShape(RoundedRectangle(cornerRadius: 14))
    }
}

// MARK: Screens

struct TerminalCard: View {
    let text: String
    let at: Date
    var compact = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                ForEach([Color.red, .yellow, .green], id: \.self) { Circle().fill($0.opacity(0.85)).frame(width: 8, height: 8) }
                Text("Terminal · \(shortAge(at))").font(.caption2.weight(.medium)).foregroundStyle(.white.opacity(0.55)).padding(.leading, 4)
                Spacer()
            }
            .padding(.horizontal, 10).padding(.vertical, 7)
            ScrollView(.vertical) {
                Text(tail)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(Color(white: 0.9))
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .textSelection(.enabled)
                    .padding(.horizontal, 10).padding(.bottom, 10)
            }
            .defaultScrollAnchor(.bottom)
            .frame(maxHeight: compact ? 120 : 220)
        }
        .background(Color(white: 0.11), in: RoundedRectangle(cornerRadius: 14))
    }

    private var tail: String {
        text.split(separator: "\n", omittingEmptySubsequences: false).suffix(40).joined(separator: "\n")
    }
}

/// The browser a helper drives. Today only the demo has a still to show;
/// for a paired dashboard it says what is missing (docs/proposals/TEND_CHAT.md
/// § Browser screens).
struct BrowserCard: View {
    let helper: Helper?
    let page: URL?
    let title: String
    let at: Date
    let live: Bool

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 6) {
                ForEach([Color.red, .yellow, .green], id: \.self) { Circle().fill($0.opacity(0.85)).frame(width: 8, height: 8) }
                HStack(spacing: 4) {
                    Image(systemName: "lock.fill").font(.system(size: 8))
                    Text(page?.absoluteString ?? "").lineLimit(1)
                }
                .font(.caption2)
                .foregroundStyle(.secondary)
                .padding(.horizontal, 8).padding(.vertical, 3)
                .frame(maxWidth: .infinity)
                .background(Theme.hairline, in: Capsule())
                Text(shortAge(at)).font(.caption2).foregroundStyle(.tertiary)
            }
            .padding(.horizontal, 10).padding(.vertical, 7)
            if live {
                Text("Browser stills aren't sent by tend yet.")
                    .font(.caption).foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, minHeight: 120)
            } else {
                DemoPage(title: title, look: helper?.look ?? .tend)
            }
        }
        .background(Theme.bubble, in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).stroke(Theme.hairline))
        .clipShape(RoundedRectangle(cornerRadius: 14))
    }
}

/// The demo helper's landing page, drawn rather than fetched.
private struct DemoPage: View {
    let title: String
    let look: BlobLook

    var body: some View {
        ZStack {
            LinearGradient(colors: [Color(hue: 0.62, saturation: 0.18, brightness: 1), Color(hue: 0.75, saturation: 0.16, brightness: 1)], startPoint: .top, endPoint: .bottom)
            HStack(spacing: 14) {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Your agents,\none chat away").font(.system(size: 17, weight: .heavy, design: .rounded)).foregroundStyle(Color(white: 0.12))
                    Text("Every computer. Every session.").font(.system(size: 10)).foregroundStyle(.secondary)
                    Capsule().fill(Theme.accent).frame(width: 70, height: 20).overlay(Text("Get Tend").font(.system(size: 9, weight: .bold)).foregroundStyle(.white))
                }
                TendBlob(look: .tend, mood: .calm, size: 64)
            }
            .padding(14)
        }
        .frame(height: 150)
    }
}

// MARK: Preview sheet

struct WebPreview: View {
    let url: URL
    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL

    var body: some View {
        NavigationStack {
            WebView(url: url)
                .ignoresSafeArea(edges: .bottom)
                .navigationTitle(url.host() ?? "")
                #if os(iOS)
                .navigationBarTitleDisplayMode(.inline)
                #endif
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) { Button("Done") { dismiss() } }
                    ToolbarItem(placement: .primaryAction) {
                        Button { openURL(url) } label: { Label("Open in Browser", systemImage: "safari") }
                    }
                }
        }
        #if os(macOS)
        .frame(minWidth: 720, minHeight: 560)
        #endif
    }
}

#if canImport(UIKit)
private struct WebView: UIViewRepresentable {
    let url: URL
    func makeUIView(context: Context) -> WKWebView { Self.load(url) }
    func updateUIView(_ view: WKWebView, context: Context) {}
}
#else
private struct WebView: NSViewRepresentable {
    let url: URL
    func makeNSView(context: Context) -> WKWebView { Self.load(url) }
    func updateNSView(_ view: WKWebView, context: Context) {}
}
#endif

extension WebView {
    /// No cookies or storage kept: a preview is a look, not a session.
    @MainActor static func load(_ url: URL) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.load(URLRequest(url: url))
        return view
    }
}
