// The main chat: Tend on top, your helpers in a row of blobs, the whole
// fleet's conversation, and one composer that hands out work.
import SwiftUI

struct ChatView: View {
    @Environment(ChatStore.self) private var store
    @Environment(\.zoomNamespace) private var zoom
    @Binding var path: [String]
    @State private var showPairing = false

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 14) {
                    ForEach(store.mainMessages) { message in
                        MessageRow(message: message, onReply: reply, onOpen: open)
                            .id(message.id)
                            .transition(.messageArrival(mine: message.author == .me))
                    }
                    typing.id("typing")
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
                .animation(.spring(response: 0.42, dampingFraction: 0.78), value: store.mainMessages.count)
                .animation(.spring(response: 0.35, dampingFraction: 0.8), value: store.tendTyping)
                .animation(.spring(response: 0.35, dampingFraction: 0.8), value: store.pendingReplies.map(\.id))
            }
            .scrollDismissesKeyboard(.interactively)
            .defaultScrollAnchor(.bottom)
            .onChange(of: store.mainMessages.count) { _, _ in scrollToEnd(proxy) }
            .onChange(of: store.tendTyping) { _, _ in scrollToEnd(proxy) }
        }
        .background { AuroraBackground() }
        .safeAreaInset(edge: .top, spacing: 0) {
            VStack(spacing: 0) {
                header
                HelperStrip(open: open)
            }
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
        .sensoryFeedback(.impact(flexibility: .soft, intensity: 0.5), trigger: store.arrivalPulse)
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
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .contentTransition(.numericText())
                    .animation(.snappy, value: subtitle)
            }
            Spacer()
            Menu {
                if store.isDemo {
                    Button { showPairing = true } label: { Label("Connect to Your Dashboard…", systemImage: "link") }
                    Button { store.startDemo(intro: true) } label: { Label("Restart Demo", systemImage: "arrow.counterclockwise") }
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

    private var subtitle: String {
        let computers = store.computers.filter(\.online).count
        let waiting = store.helpers.filter { $0.state == .needsYou }.count
        var parts: [String] = []
        if store.isDemo { parts.append(String(localized: "Demo")) }
        parts.append(String(localized: "\(store.helpers.count) helpers · \(computers) computers"))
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
    let open: (String) -> Void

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
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityLabel("\(helper.handle), \(helper.state.label), on \(helper.host)")
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 6)
            .animation(.spring(response: 0.5, dampingFraction: 0.72), value: ordered.map(\.id))
        }
    }

    private var ordered: [Helper] {
        let rank: [HelperState: Int] = [.needsYou: 0, .working: 1, .finished: 2, .idle: 3, .offline: 4]
        return store.helpers.sorted { (rank[$0.state] ?? 9) < (rank[$1.state] ?? 9) }
    }
}
