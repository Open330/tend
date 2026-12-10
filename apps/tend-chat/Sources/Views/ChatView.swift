// The chat as rooms side by side: Tend's room first, then one room per
// helper, in the order they showed up. Swipe (or tap a face in the header)
// to move between them. A message you send a helper from Tend's room
// leaves for that helper's room once it is on its way; a receipt stays.
// Each helper's room is tinted with its colour.
import SwiftUI

struct ChatPager: View {
    static let tend = "tend"

    @Environment(ChatStore.self) private var store
    @State private var page: String?
    @State private var showPairing = false
    @State private var showSettings = false
    @State private var customizing: String?

    init(initial: String = ChatPager.tend) {
        _page = State(initialValue: initial)
    }

    private var pages: [String] { [Self.tend] + store.rooms }
    private var current: String { page.flatMap { pages.contains($0) ? $0 : nil } ?? Self.tend }
    private var currentHelper: Helper? { current == Self.tend ? nil : store.helper(current) }

    var body: some View {
        ScrollView(.horizontal) {
            LazyHStack(spacing: 0) {
                ForEach(pages, id: \.self) { id in
                    Group {
                        if id == Self.tend {
                            TendRoom(go: go)
                        } else {
                            HelperRoom(helperID: id, go: go)
                        }
                    }
                    .containerRelativeFrame(.horizontal)
                    // Rooms ease back as they slide away.
                    .scrollTransition(.interactive, axis: .horizontal) { content, phase in
                        content
                            .scaleEffect(1 - abs(phase.value) * 0.06)
                            .opacity(1 - abs(phase.value) * 0.4)
                    }
                    .id(id)
                }
            }
            .scrollTargetLayout()
        }
        .scrollTargetBehavior(.paging)
        .scrollPosition(id: $page)
        .scrollIndicators(.hidden)
        .background(Theme.paper.ignoresSafeArea())
        .safeAreaInset(edge: .top, spacing: 0) { header }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            Composer(thread: currentHelper?.id)
                .environment(\.roomLook, currentHelper?.look)
                .id(currentHelper?.id ?? Self.tend)
        }
        #if os(iOS)
        .toolbar(.hidden, for: .navigationBar)
        .sheet(isPresented: $showSettings) { SettingsView(standalone: true) }
        #endif
        .sheet(isPresented: $showPairing) { PairingView() }
        .sheet(item: Binding(get: { customizing.map(SheetID.init) }, set: { customizing = $0?.id })) { HelperStyleSheet(helperID: $0.id) }
        .tendFeedback(.impact(flexibility: .soft, intensity: 0.5), trigger: store.arrivalPulse)
        .tendFeedback(.selection, trigger: current)
        .onChange(of: store.openRequest, initial: true) { _, helper in
            guard let helper else { return }
            store.openRequest = nil
            go(helper)
        }
        .onChange(of: store.rooms) { _, rooms in
            // A room that closed (its helper left) hands you back to Tend.
            if page != Self.tend, let page, !rooms.contains(page) { go(Self.tend) }
        }
        .onChange(of: current) { _, _ in store.replyTarget = nil }
    }

    private func go(_ id: String) {
        withAnimation(.spring(response: 0.5, dampingFraction: 0.86)) { page = id }
    }

    private func step(_ by: Int) {
        guard let index = pages.firstIndex(of: current) else { return }
        go(pages[max(0, min(pages.count - 1, index + by))])
    }

    // MARK: Header

    /// Floats over the room: no bar, only a fade, so the room shows through.
    private var header: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 12) {
                InteractiveBlob(
                    look: currentHelper?.look ?? .tend,
                    mood: currentHelper?.state.mood ?? (store.tendTyping || store.helpers.contains { $0.state == .working } ? .working : .calm),
                    size: 40,
                    phase: currentHelper?.look.hue ?? 0,
                    gaze: store.composing ? CGSize(width: 0.2, height: 0.9) : .zero,
                    draggable: true,
                    hop: store.sendPulse + (currentHelper.map { store.receivedPulse[$0.id] ?? 0 } ?? store.arrivalPulse)
                )
                .id("face-\(current)")
                .transition(.scale(scale: 0.6).combined(with: .opacity))
                VStack(alignment: .leading, spacing: 1) {
                    Text(currentHelper.map { "@\($0.handle)" } ?? "Tend")
                        .font(.rounded(.title3, weight: .bold))
                        .foregroundStyle(currentHelper.map { Theme.tint($0.look) } ?? .primary)
                        .lineLimit(1)
                    Text(subtitle)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .contentTransition(.numericText())
                }
                .id("title-\(current)")
                .transition(.opacity.combined(with: .offset(y: 4)))
                Spacer(minLength: 8)
                menu
            }
            .animation(.spring(response: 0.4, dampingFraction: 0.82), value: current)
            RoomTabs(pages: pages, current: current, go: go)
        }
        .padding(.horizontal, 16)
        .padding(.top, 8)
        .padding(.bottom, 20)
        .background { TopFade(tint: currentHelper.map { Theme.tint($0.look) }) }
        .background {
            // ⌘[ and ⌘] move between rooms.
            HStack {
                Button("Previous Room") { step(-1) }.keyboardShortcut("[", modifiers: .command)
                Button("Next Room") { step(1) }.keyboardShortcut("]", modifiers: .command)
            }
            .opacity(0)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
        }
    }

    private var menu: some View {
        Menu {
            #if os(macOS)
            SettingsLink { Label("Settings…", systemImage: "gearshape") }
            #else
            Button { showSettings = true } label: { Label("Settings", systemImage: "gearshape") }
            #endif
            if let helper = currentHelper {
                Button { customizing = helper.id } label: { Label("Customize…", systemImage: "paintbrush") }
            }
            Divider()
            if store.isDemo {
                Button { showPairing = true } label: { Label("Connect to Your Dashboard…", systemImage: "link") }
                Button { store.startDemo(intro: true, fresh: true); go(Self.tend) } label: { Label("Restart Demo", systemImage: "arrow.counterclockwise") }
            } else {
                Button(role: .destructive) { store.signOut() } label: { Label("Sign Out", systemImage: "rectangle.portrait.and.arrow.right") }
            }
        } label: {
            Image(systemName: store.isDemo ? "sparkles" : "ellipsis")
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(currentHelper.map { Theme.tint($0.look) } ?? Theme.accent)
                .frame(width: 34, height: 34)
                .background(.ultraThinMaterial, in: Circle())
                .overlay(Circle().stroke(Theme.hairline))
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
    }

    private var subtitle: String {
        if let helper = currentHelper {
            return [helper.host, helper.project, helper.state.label].compactMap { $0 }.joined(separator: " · ")
        }
        let computers = store.computers.filter(\.online).count
        let waiting = store.helpers.filter { $0.state == .needsYou }.count
        var parts: [String] = []
        if store.isDemo { parts.append(String(localized: "Demo")) }
        parts.append(String(localized: "\(computers) computers"))
        if waiting > 0 { parts.append(String(localized: "\(waiting) need you")) }
        return parts.joined(separator: " · ")
    }
}

/// The faces of every room: Tend, then each helper. The one you are in
/// stands out with its name; one that just got a message from you hops.
private struct RoomTabs: View {
    @Environment(ChatStore.self) private var store
    let pages: [String]
    let current: String
    let go: (String) -> Void

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 4) {
                    ForEach(pages, id: \.self) { id in
                        tab(id).id(id)
                    }
                }
                .padding(2)
            }
            .onChange(of: current) { _, id in
                withAnimation(.spring(response: 0.45, dampingFraction: 0.85)) { proxy.scrollTo(id, anchor: .center) }
            }
        }
        .animation(.spring(response: 0.4, dampingFraction: 0.78), value: current)
        .animation(.spring(response: 0.45, dampingFraction: 0.8), value: pages)
    }

    private func tab(_ id: String) -> some View {
        let helper = id == ChatPager.tend ? nil : store.helper(id)
        let look = helper?.look ?? .tend
        let selected = id == current
        let tint = helper.map { Theme.tint($0.look) } ?? Theme.accent
        return Button { go(id) } label: {
            HStack(spacing: 5) {
                InteractiveBlob(look: look, mood: helper?.state.mood ?? .calm, size: 24, phase: look.hue, hop: store.receivedPulse[id] ?? 0, live: false) { go(id) }
                    .overlay(alignment: .topTrailing) {
                        if helper?.state == .needsYou {
                            Circle().fill(Color.orange).frame(width: 7, height: 7)
                                .overlay(Circle().stroke(Theme.paper, lineWidth: 1.5))
                        }
                    }
                if selected {
                    Text(helper.map { "@\($0.handle)" } ?? "Tend")
                        .font(.rounded(.caption, weight: .bold))
                        .foregroundStyle(tint)
                        .lineLimit(1)
                        .fixedSize()
                        .transition(.opacity.combined(with: .scale(scale: 0.8, anchor: .leading)))
                }
            }
            .padding(.leading, 4)
            .padding(.trailing, selected ? 10 : 4)
            .padding(.vertical, 3)
            .background {
                if selected {
                    Capsule().fill(tint.opacity(0.13))
                        .overlay(Capsule().stroke(tint.opacity(0.28), lineWidth: 1))
                }
            }
            .opacity(selected ? 1 : 0.85)
        }
        .buttonStyle(Squishy())
        .accessibilityLabel(helper.map { "@\($0.handle), \($0.state.label)" } ?? "Tend")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// The top of the screen, see-through: the room shows under it and fades
/// out behind the title, with a blur that thins to nothing.
struct TopFade: View {
    var tint: Color?

    var body: some View {
        ZStack {
            Rectangle().fill(.ultraThinMaterial)
                .mask(LinearGradient(stops: [.init(color: .black, location: 0), .init(color: .black, location: 0.7), .init(color: .clear, location: 1)], startPoint: .top, endPoint: .bottom))
            // Solid enough behind the title and faces to read them; the
            // last stretch melts into the room.
            LinearGradient(stops: [
                .init(color: Theme.paper.opacity(0.94), location: 0),
                .init(color: Theme.paper.opacity(0.86), location: 0.72),
                .init(color: Theme.paper.opacity(0), location: 1),
            ], startPoint: .top, endPoint: .bottom)
            if let tint {
                LinearGradient(colors: [tint.opacity(0.10), tint.opacity(0)], startPoint: .top, endPoint: .bottom)
            }
        }
        .ignoresSafeArea(edges: .top)
        .allowsHitTesting(false)
    }
}

/// The same at the bottom, under the composer.
struct BottomFade: View {
    var body: some View {
        ZStack {
            Rectangle().fill(.ultraThinMaterial)
                .mask(LinearGradient(stops: [.init(color: .clear, location: 0), .init(color: .black, location: 0.45)], startPoint: .top, endPoint: .bottom))
            LinearGradient(stops: [
                .init(color: Theme.paper.opacity(0), location: 0),
                .init(color: Theme.paper.opacity(0.8), location: 0.4),
                .init(color: Theme.paper.opacity(0.94), location: 1),
            ], startPoint: .top, endPoint: .bottom)
        }
        .ignoresSafeArea(edges: .bottom)
        .allowsHitTesting(false)
    }
}

// MARK: Tend's room

/// Tend's room: what you ask Tend, Tend's answers, and the helpers' news
/// as short cards that lead to their rooms. A helper's question can be
/// answered right here.
struct TendRoom: View {
    @Environment(ChatStore.self) private var store
    let go: (String) -> Void

    var body: some View {
        let main = store.mainMessages
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 14) {
                    ForEach(main) { message in
                        TendRoomRow(message: message, go: go)
                            .id(message.id)
                            .transition(.messageArrival(mine: message.author == .me))
                    }
                    typing.id("typing")
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
                .animation(.spring(response: 0.42, dampingFraction: 0.78), value: main.count)
                .animation(.spring(response: 0.35, dampingFraction: 0.8), value: store.tendTyping)
            }
            .scrollDismissesKeyboard(.interactively)
            .defaultScrollAnchor(.bottom)
            .onChange(of: main.count) { _, _ in scrollToEnd(proxy) }
            .onChange(of: store.tendTyping) { _, _ in scrollToEnd(proxy) }
        }
    }

    private func scrollToEnd(_ proxy: ScrollViewProxy) {
        withAnimation(.spring(response: 0.45, dampingFraction: 0.85)) { proxy.scrollTo("typing", anchor: .bottom) }
    }

    @ViewBuilder
    private var typing: some View {
        if store.tendTyping {
            HStack(alignment: .bottom, spacing: 10) {
                TendBlob(look: .tend, mood: .working, size: 34)
                TypingBubble(look: .tend)
            }
            .transition(.messageArrival(mine: false))
        } else {
            Color.clear.frame(height: 1)
        }
    }
}

/// One line of Tend's room.
private struct TendRoomRow: View {
    @Environment(ChatStore.self) private var store
    let message: ChatMessage
    let go: (String) -> Void

    var body: some View {
        switch message.author {
        case .me where !message.recipients.isEmpty && message.settled == true:
            Receipt(message: message, go: go)
                .transition(.asymmetric(insertion: .scale(scale: 0.7, anchor: .trailing).combined(with: .opacity), removal: .opacity))
        case .me where !message.recipients.isEmpty:
            MessageRow(message: message, onReply: reply, onOpen: go)
                // On its way: the bubble slides off toward the helper's room.
                .transition(.asymmetric(insertion: .opacity, removal: .offset(x: 260).combined(with: .opacity).combined(with: .scale(scale: 0.7, anchor: .trailing))))
        case .helper(let id) where message.kind == .note:
            NewsLine(message: message, helperID: id, go: go)
        case .helper(let id):
            NewsCard(message: message, helperID: id, go: go)
        default:
            MessageRow(message: message, onReply: reply, onOpen: go)
        }
    }

    private func reply(_ helperID: String) { store.replyTarget = helperID }
}

/// What stays in Tend's room after a message moved to a helper's room.
private struct Receipt: View {
    @Environment(ChatStore.self) private var store
    let message: ChatMessage
    let go: (String) -> Void

    var body: some View {
        let helpers = message.recipients.compactMap { store.helper($0) }
        let single = helpers.count == 1 ? helpers.first : nil
        let tint = single.map { Theme.tint($0.look) } ?? Theme.accent
        HStack {
            Spacer(minLength: 48)
            Button { if let single { go(single.id) } } label: {
                HStack(spacing: 6) {
                    HStack(spacing: -6) {
                        ForEach(helpers.prefix(3)) { TendBlob(look: $0.look, mood: $0.state.mood, size: 18, live: false) }
                    }
                    Text(gist(helpers))
                        .lineLimit(1)
                        .font(.rounded(.subheadline))
                        .foregroundStyle(.primary.opacity(0.75))
                    Image(systemName: "arrow.right")
                        .font(.system(size: 10, weight: .bold))
                    Text(single.map { "@\($0.handle)" } ?? String(localized: "to \(helpers.count) helpers"))
                        .font(.rounded(.caption, weight: .bold))
                        .lineLimit(1)
                        .fixedSize()
                    Image(systemName: status.symbol).font(.caption2)
                }
                .foregroundStyle(status.failed ? Color.red : tint)
                .padding(.horizontal, 10).padding(.vertical, 6)
                .background(tint.opacity(0.1), in: Capsule())
                .overlay(Capsule().stroke(tint.opacity(0.2)))
            }
            .buttonStyle(Squishy())
        }
        .accessibilityElement(children: .combine)
        .accessibilityHint("Opens the helper's room")
    }

    /// The message without the @handles that only said where it goes.
    private func gist(_ helpers: [Helper]) -> String {
        let text = ChatStore.stripAddress(message.text, handles: helpers.map(\.handle))
        return text.firstLine ?? text
    }

    private var status: (symbol: String, failed: Bool) {
        let states = Array(message.delivery.values)
        if states.contains(where: { if case .failed = $0 { true } else { false } }) { return ("exclamationmark.circle.fill", true) }
        if states.allSatisfy({ $0 == .delivered }) { return ("checkmark.circle.fill", false) }
        return ("clock", false)
    }
}

/// A helper's message as Tend's room shows it: who, the gist, and the
/// way into its room. Questions keep their answer chips here.
private struct NewsCard: View {
    @Environment(ChatStore.self) private var store
    let message: ChatMessage
    let helperID: String
    let go: (String) -> Void

    var body: some View {
        let helper = store.helper(helperID)
        let look = helper?.look ?? .seeded(helperID)
        let tint = Theme.tint(look)
        let asking: Bool = { if case .question = message.kind { true } else { false } }()
        VStack(alignment: .leading, spacing: 8) {
            Button { go(helperID) } label: {
                HStack(alignment: .top, spacing: 10) {
                    TendBlob(look: look, mood: helper?.state.mood ?? .sleeping, size: 32, phase: look.hue, live: false)
                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 6) {
                            Text(helper.map { "@\($0.handle)" } ?? String(localized: "a helper"))
                                .font(.rounded(.caption, weight: .bold))
                                .foregroundStyle(tint)
                            if let helper {
                                Text(helper.host).font(.caption2).foregroundStyle(.secondary)
                            }
                            Text(shortAge(message.at)).font(.caption2).foregroundStyle(.tertiary)
                            Spacer(minLength: 4)
                            Image(systemName: "chevron.right").font(.caption2.weight(.bold)).foregroundStyle(tint.opacity(0.6))
                        }
                        Text(MessageRow.markdown(message.shown))
                            .font(.rounded(.subheadline))
                            .foregroundStyle(.primary)
                            .lineLimit(asking ? 8 : 3)
                            .multilineTextAlignment(.leading)
                        if !message.attachments.isEmpty {
                            AttachmentSummary(attachments: message.attachments, tint: tint)
                        }
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(Squishy())
            if case .question(let options) = message.kind, !options.isEmpty {
                ChoiceChips(options: options, chosen: message.answered) { store.answer($0, to: message.id) }
                    .padding(.leading, 42)
            } else if asking {
                Button { store.replyTarget = helperID } label: {
                    Label("Reply", systemImage: "arrowshape.turn.up.left.fill").font(.rounded(.caption, weight: .semibold))
                }
                .buttonStyle(Squishy())
                .foregroundStyle(tint)
                .padding(.leading, 42)
            }
        }
        .padding(12)
        .background(Theme.roomBubble(look), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(asking ? Color.orange.opacity(0.6) : tint.opacity(0.22), lineWidth: asking ? 1.5 : 1))
        .padding(.trailing, 24)
        .contextMenu {
            Button { store.replyTarget = helperID } label: { Label("Reply", systemImage: "arrowshape.turn.up.left") }
            Button { go(helperID) } label: { Label("Open Thread", systemImage: "bubble.left.and.bubble.right") }
        }
    }
}

/// "PR #842", "Browser": what a report carries, in one line.
private struct AttachmentSummary: View {
    let attachments: [Attachment]
    let tint: Color

    var body: some View {
        HStack(spacing: 6) {
            ForEach(attachments.prefix(3)) { attachment in
                Label(title(attachment), systemImage: symbol(attachment))
                    .font(.rounded(.caption2, weight: .semibold))
                    .lineLimit(1)
                    .padding(.horizontal, 7).padding(.vertical, 3)
                    .background(tint.opacity(0.12), in: Capsule())
                    .foregroundStyle(tint)
            }
        }
    }

    private func title(_ attachment: Attachment) -> String {
        switch attachment.kind {
        case .pullRequest(_, _, let number): "#\(number)"
        case .artifact: String(localized: "Artifact")
        case .image: String(localized: "Picture")
        case .link(let url): url.host() ?? url.absoluteString
        case .terminal: String(localized: "Terminal")
        case .browser: String(localized: "Browser")
        }
    }

    private func symbol(_ attachment: Attachment) -> String {
        switch attachment.kind {
        case .pullRequest: "arrow.triangle.pull"
        case .artifact: "doc.richtext"
        case .image: "photo"
        case .link: "link"
        case .terminal: "terminal"
        case .browser: "safari"
        }
    }
}

/// A helper's small news ("starting on…"): one quiet line.
private struct NewsLine: View {
    @Environment(ChatStore.self) private var store
    let message: ChatMessage
    let helperID: String
    let go: (String) -> Void

    var body: some View {
        let helper = store.helper(helperID)
        let look = helper?.look ?? .seeded(helperID)
        Button { go(helperID) } label: {
            HStack(spacing: 7) {
                TendBlob(look: look, mood: helper?.state.mood ?? .sleeping, size: 20, live: false)
                Text(helper.map { "@\($0.handle)" } ?? "").font(.rounded(.caption, weight: .bold)).foregroundStyle(Theme.tint(look))
                Text(message.shown).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                Text(shortAge(message.at)).font(.caption2).foregroundStyle(.tertiary)
            }
            .padding(.leading, 6)
        }
        .buttonStyle(Squishy())
    }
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

/// A string as a sheet's item.
struct SheetID: Identifiable {
    let id: String
}

/// Needs you, working, finished, resting, offline.
enum HelperOrder {
    static func sorted(_ helpers: [Helper]) -> [Helper] {
        let rank: [HelperState: Int] = [.needsYou: 0, .working: 1, .finished: 2, .idle: 3, .offline: 4]
        return helpers.sorted { (rank[$0.state] ?? 9) < (rank[$1.state] ?? 9) }
    }
}
