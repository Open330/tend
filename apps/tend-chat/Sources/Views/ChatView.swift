// The main chat: Tend on top, your helpers in a row of blobs, the whole
// fleet's conversation, and one composer that hands out work.
import SwiftUI

struct ChatView: View {
    @Environment(ChatStore.self) private var store
    @Environment(\.zoomNamespace) private var zoom
    @Binding var path: [String]
    @State private var showPairing = false
    @State private var showSettings = false
    /// The stacked helper row, opened by tapping the stack.
    @State private var rosterOpen = false
    @Namespace private var faces

    private var stripShown: Bool { store.prefs.helperRow == .always || rosterOpen }

    var body: some View {
        let main = store.mainMessages
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 14) {
                    ForEach(main) { message in
                        MessageRow(message: message, onReply: reply, onOpen: open)
                            .id(message.id)
                            .transition(.messageArrival(mine: message.author == .me))
                    }
                    typing.id("typing")
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
                .animation(.spring(response: 0.42, dampingFraction: 0.78), value: main.count)
                .animation(.spring(response: 0.35, dampingFraction: 0.8), value: store.tendTyping)
                .animation(.spring(response: 0.35, dampingFraction: 0.8), value: store.pendingReplies.map(\.id))
            }
            .scrollDismissesKeyboard(.interactively)
            .defaultScrollAnchor(.bottom)
            .onChange(of: main.count) { _, _ in scrollToEnd(proxy) }
            .onChange(of: store.tendTyping) { _, _ in scrollToEnd(proxy) }
        }
        .background { AuroraBackground() }
        .safeAreaInset(edge: .top, spacing: 0) {
            VStack(spacing: 0) {
                header
                if stripShown {
                    HelperStrip(faces: faces, open: open)
                        .transition(.asymmetric(insertion: .opacity.combined(with: .move(edge: .top)), removal: .opacity))
                }
            }
            .animation(.spring(response: 0.45, dampingFraction: 0.78), value: stripShown)
            .background { Theme.chrome.background(.ultraThinMaterial).ignoresSafeArea(edges: .top) }
            .overlay(alignment: .bottom) { Divider().opacity(0.4) }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            Composer(thread: nil)
        }
        #if os(iOS)
        .toolbar(.hidden, for: .navigationBar)
        #endif
        .sheet(isPresented: $showPairing) { PairingView() }
        #if os(iOS)
        .sheet(isPresented: $showSettings) { SettingsView(standalone: true) }
        #endif
        .tendFeedback(.impact(flexibility: .soft, intensity: 0.5), trigger: store.arrivalPulse)
        .tendFeedback(.selection, trigger: rosterOpen)
        .onChange(of: store.sendPulse) { _, _ in fold() }
        .onChange(of: path.count) { _, _ in fold() }
    }

    private func scrollToEnd(_ proxy: ScrollViewProxy) {
        withAnimation(.spring(response: 0.45, dampingFraction: 0.85)) { proxy.scrollTo("typing", anchor: .bottom) }
    }

    /// Tend or helpers "typing": who is about to say something.
    @ViewBuilder
    private var typing: some View {
        VStack(alignment: .leading, spacing: 10) {
            if store.tendTyping {
                HStack(alignment: .bottom, spacing: 10) {
                    TendBlob(look: .tend, mood: .working, size: 34)
                    TypingBubble(look: .tend)
                }
                .transition(.messageArrival(mine: false))
            }
            ForEach(store.pendingReplies) { helper in
                HStack(alignment: .bottom, spacing: 10) {
                    TendBlob(look: helper.look, mood: .working, size: 34, phase: helper.look.hue)
                    TypingBubble(look: helper.look)
                    Text("@\(helper.handle)").font(.rounded(.caption2, weight: .semibold)).foregroundStyle(Theme.tint(helper.look))
                }
                .transition(.messageArrival(mine: false))
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var header: some View {
        HStack(spacing: 12) {
            InteractiveBlob(
                look: .tend,
                mood: store.tendTyping || store.helpers.contains { $0.state == .working } ? .working : .calm,
                size: 46,
                gaze: store.composing ? CGSize(width: 0.2, height: 0.9) : .zero,
                draggable: true,
                hop: store.sendPulse + store.arrivalPulse
            )
            VStack(alignment: .leading, spacing: 1) {
                Text("Tend").font(.rounded(.title3, weight: .bold))
                Text(subtitle)
                    .lineLimit(1)
                    .minimumScaleFactor(0.85)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .contentTransition(.numericText())
                    .animation(.snappy, value: subtitle)
            }
            Spacer(minLength: 8)
            if store.prefs.helperRow == .compact, !store.helpers.isEmpty {
                HelperStack(faces: faces, open: rosterOpen) {
                    withAnimation(.spring(response: 0.45, dampingFraction: 0.75)) { rosterOpen.toggle() }
                }
            }
            Menu {
                settingsItem
                Divider()
                if store.isDemo {
                    Button { showPairing = true } label: { Label("Connect to Your Dashboard…", systemImage: "link") }
                    Button { store.startDemo(intro: true, fresh: true) } label: { Label("Restart Demo", systemImage: "arrow.counterclockwise") }
                } else {
                    Button(role: .destructive) { store.signOut() } label: { Label("Sign Out", systemImage: "rectangle.portrait.and.arrow.right") }
                }
            } label: {
                Image(systemName: store.isDemo ? "sparkles" : "ellipsis")
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                    .frame(width: 34, height: 34)
                    .background(Theme.bubble, in: Circle())
            }
            .menuStyle(.button)
            .buttonStyle(.plain)
            .menuIndicator(.hidden)
            .fixedSize()
        }
        .padding(.horizontal, 16)
        .padding(.top, 10)
        .padding(.bottom, 4)
    }

    @ViewBuilder
    private var settingsItem: some View {
        #if os(macOS)
        SettingsLink { Label("Settings…", systemImage: "gearshape") }
        #else
        Button { showSettings = true } label: { Label("Settings", systemImage: "gearshape") }
        #endif
    }

    /// The stack folds back once you do something else.
    private func fold() {
        guard rosterOpen else { return }
        withAnimation(.spring(response: 0.45, dampingFraction: 0.8)) { rosterOpen = false }
    }

    private var subtitle: String {
        let computers = store.computers.filter(\.online).count
        let waiting = store.helpers.filter { $0.state == .needsYou }.count
        var parts: [String] = []
        if store.isDemo { parts.append(String(localized: "Demo")) }
        // With the stack showing the faces, the computer count is enough room.
        if store.prefs.helperRow == .compact {
            parts.append(String(localized: "\(computers) computers"))
        } else {
            parts.append(String(localized: "\(store.helpers.count) helpers · \(computers) computers"))
        }
        if waiting > 0 { parts.append(String(localized: "\(waiting) need you")) }
        return parts.joined(separator: " · ")
    }

    private func reply(_ helperID: String) { store.replyTarget = helperID }
    private func open(_ helperID: String) { path.append(helperID) }
}

extension AnyTransition {
    /// New messages grow out of their speaker's side and settle.
    static func messageArrival(mine: Bool) -> AnyTransition {
        .asymmetric(
            insertion: .scale(scale: 0.6, anchor: mine ? .bottomTrailing : .bottomLeading)
                .combined(with: .opacity)
                .combined(with: .offset(y: 14)),
            removal: .opacity
        )
    }
}

/// Your helpers as a row of blobs, the ones that need you first. They
/// re-sort with a spring as states change; tap one to open its thread.
struct HelperStrip: View {
    @Environment(ChatStore.self) private var store
    @Environment(\.zoomNamespace) private var zoom
    /// Shared with the stack, so faces fly between the two.
    var faces: Namespace.ID? = nil
    let open: (String) -> Void
    @State private var customizing: String?

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(alignment: .top, spacing: 12) {
                ForEach(ordered) { helper in
                    VStack(spacing: 3) {
                        InteractiveBlob(look: helper.look, mood: helper.state.mood, size: 48, phase: helper.look.hue) {
                            Task { @MainActor in
                                try? await Task.sleep(for: .milliseconds(140))
                                open(helper.id)
                            }
                        }
                        .matchedFace(helper.id, in: faces)
                        .zoomSource(helper.id, in: zoom)
                        Text(helper.handle)
                            .font(.rounded(.caption2, weight: .semibold))
                            .lineLimit(1)
                            .frame(maxWidth: 66)
                        Text(helper.host).font(.system(size: 9, weight: .medium)).foregroundStyle(.secondary).lineLimit(1)
                    }
                    .padding(.top, 4)
                    .transition(.scale(scale: 0.3).combined(with: .opacity))
                    .contextMenu {
                        Button { store.replyTarget = helper.id } label: { Label("Reply", systemImage: "arrowshape.turn.up.left") }
                        Button { open(helper.id) } label: { Label("Open Thread", systemImage: "bubble.left.and.bubble.right") }
                        Button { customizing = helper.id } label: { Label("Customize…", systemImage: "paintbrush") }
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityLabel("\(helper.handle), \(helper.state.label), on \(helper.host)")
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 6)
            .animation(.spring(response: 0.5, dampingFraction: 0.72), value: ordered.map(\.id))
        }
        .sheet(item: Binding(get: { customizing.map(SheetID.init) }, set: { customizing = $0?.id })) { item in
            HelperStyleSheet(helperID: item.id)
        }
    }

    private var ordered: [Helper] { Self.order(store.helpers) }

    /// Needs you, working, finished, resting, offline.
    static func order(_ helpers: [Helper]) -> [Helper] {
        let rank: [HelperState: Int] = [.needsYou: 0, .working: 1, .finished: 2, .idle: 3, .offline: 4]
        return helpers.sorted { (rank[$0.state] ?? 9) < (rank[$1.state] ?? 9) }
    }
}

/// A string as a sheet's item.
struct SheetID: Identifiable {
    let id: String
}

/// The helpers folded into the header: up to four overlapping faces, the
/// ones that need you first, and a count of the rest. Tap: the row opens
/// and the faces fly into it; tap again (or do something) and they fold.
struct HelperStack: View {
    @Environment(ChatStore.self) private var store
    let faces: Namespace.ID
    let open: Bool
    let toggle: () -> Void

    var body: some View {
        let ordered = HelperStrip.order(store.helpers)
        let shown = Array(ordered.prefix(3))
        let waiting = store.helpers.filter { $0.state == .needsYou }.count
        Button(action: toggle) {
            HStack(spacing: 6) {
                if open {
                    Image(systemName: "chevron.up")
                        .font(.system(size: 12, weight: .bold))
                        .foregroundStyle(.secondary)
                        .transition(.scale.combined(with: .opacity))
                } else {
                    HStack(spacing: store.prefs.avatars == .letters ? -2 : -9) {
                        ForEach(Array(shown.enumerated()), id: \.element.id) { index, helper in
                            TendBlob(look: helper.look, mood: helper.state.mood, size: 28, phase: helper.look.hue)
                                .matchedFace(helper.id, in: faces)
                                .zIndex(Double(shown.count - index))
                        }
                    }
                    if ordered.count > shown.count {
                        Text("+\(ordered.count - shown.count)")
                            .font(.rounded(.caption2, weight: .bold))
                            .foregroundStyle(.secondary)
                    }
                }
            }
            .padding(.leading, open ? 10 : 6)
            .padding(.trailing, 10)
            .frame(height: 38)
            .background(Theme.bubble, in: Capsule())
            .overlay(Capsule().stroke(waiting > 0 && !open ? Color.orange.opacity(0.45) : Theme.hairline, lineWidth: 1))
            .contentShape(Capsule())
        }
        .buttonStyle(Squishy())
        .accessibilityLabel(open ? String(localized: "Fold helpers") : String(localized: "\(store.helpers.count) helpers, \(waiting) need you"))
    }
}

extension View {
    /// The same face in the stack and in the row, so it flies between them.
    @ViewBuilder
    func matchedFace(_ id: String, in namespace: Namespace.ID?) -> some View {
        if let namespace {
            matchedGeometryEffect(id: "face-\(id)", in: namespace)
        } else {
            self
        }
    }
}
