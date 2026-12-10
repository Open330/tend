// The main chat: Tend on top, your helpers in a row of blobs, the whole
// fleet's conversation, and one composer that hands out work.
import SwiftUI

struct ChatView: View {
    @Environment(ChatStore.self) private var store
    @Binding var path: [String]
    @State private var showPairing = false

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 16) {
                    ForEach(store.mainMessages) { message in
                        MessageRow(message: message, onReply: reply, onOpen: open).id(message.id)
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
            }
            .defaultScrollAnchor(.bottom)
            .onChange(of: store.mainMessages.last?.id) { _, last in
                guard let last else { return }
                withAnimation(.spring(duration: 0.35)) { proxy.scrollTo(last, anchor: .bottom) }
            }
        }
        .background(Theme.canvas)
        .safeAreaInset(edge: .top, spacing: 0) {
            VStack(spacing: 0) {
                header
                HelperStrip(open: open)
                Divider().opacity(0.5)
            }
            .background(.bar)
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            Composer(thread: nil)
        }
        #if os(iOS)
        .toolbar(.hidden, for: .navigationBar)
        #endif
        .sheet(isPresented: $showPairing) { PairingView() }
    }

    private var header: some View {
        HStack(spacing: 12) {
            TendBlob(look: .tend, mood: store.helpers.contains { $0.state == .working } ? .working : .calm, size: 44)
            VStack(alignment: .leading, spacing: 1) {
                Text("Tend").font(.rounded(.title3, weight: .bold))
                Text(subtitle).font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            Menu {
                if store.isDemo {
                    Button { showPairing = true } label: { Label("Connect to Your Dashboard…", systemImage: "link") }
                    Button { store.startDemo() } label: { Label("Restart Demo", systemImage: "arrow.counterclockwise") }
                } else {
                    Button(role: .destructive) { store.signOut() } label: { Label("Sign Out", systemImage: "rectangle.portrait.and.arrow.right") }
                }
            } label: {
                Image(systemName: store.isDemo ? "sparkles" : "ellipsis.circle")
                    .font(.title3)
                    .frame(width: 32, height: 32)
            }
            .menuStyle(.borderlessButton)
            .fixedSize()
        }
        .padding(.horizontal, 16)
        .padding(.top, 10)
        .padding(.bottom, 6)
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

/// Your helpers as a row of blobs, the ones that need you first.
struct HelperStrip: View {
    @Environment(ChatStore.self) private var store
    let open: (String) -> Void

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(alignment: .top, spacing: 14) {
                ForEach(ordered) { helper in
                    Button { open(helper.id) } label: {
                        VStack(spacing: 4) {
                            TendBlob(look: helper.look, mood: helper.state.mood, size: 46, phase: helper.look.hue)
                            Text(helper.handle)
                                .font(.rounded(.caption2, weight: .semibold))
                                .lineLimit(1)
                                .frame(maxWidth: 64)
                            Text(helper.host).font(.system(size: 9)).foregroundStyle(.secondary).lineLimit(1)
                        }
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("\(helper.handle), \(helper.state.label), on \(helper.host)")
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
        }
    }

    private var ordered: [Helper] {
        let rank: [HelperState: Int] = [.needsYou: 0, .working: 1, .finished: 2, .idle: 3, .offline: 4]
        return store.helpers.sorted { (rank[$0.state] ?? 9) < (rank[$1.state] ?? 9) }
    }
}
