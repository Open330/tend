// Tend's room: what you ask Tend, Tend's answers, and the helpers' news
// as short cards that lead to their rooms.
import SwiftUI

// MARK: Tend's room

/// Tend's room: what you ask Tend, Tend's answers, and the helpers' news
/// as short cards that lead to their rooms. A helper's question can be
/// answered right here.
struct TendRoom: View {
    @Environment(ChatStore.self) private var store
    let go: (String) -> Void
    var top = RoomTop(headerHeight: 0, inset: 0, reveal: 0, tucked: { _ in })
    @State private var viewport: CGRect = .zero
    /// Where the end of the conversation is on screen (∞ when far away):
    /// new messages scroll into view only if you were already near it.
    @State private var endY: CGFloat = 0

    var body: some View {
        let main = store.mainMessages
        ScrollViewReader { proxy in
            ScrollView {
                VStack(spacing: 0) {
                    FleetOverview(go: go)
                        .tucks(top)
                        .id("top")
                        .padding(.horizontal, 16)
                        .padding(.top, 8)
                    LazyVStack(alignment: .leading, spacing: 14) {
                        ForEach(main) { message in
                            TendRoomRow(message: message, go: go)
                                .id(message.id)
                                .transition(.messageArrival(mine: message.author == .me))
                        }
                        typing.id("typing")
                        Color.clear.frame(height: 1)
                            .onGeometryChange(for: CGFloat.self) { $0.frame(in: .global).minY } action: { endY = $0 }
                            .onDisappear { endY = .infinity }
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 12)
                    .animation(.spring(response: 0.42, dampingFraction: 0.78), value: main.count)
                    .animation(.spring(response: 0.35, dampingFraction: 0.8), value: store.tendTyping)
                }
                // Short conversations start at the top, not the bottom.
                .frame(minHeight: max(0, viewport.height - top.inset - 1), alignment: .top)
            }
            .contentMargins(.top, top.inset, for: .scrollContent)
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { viewport = $0 }
            .scrollDismissesKeyboard(.interactively)
            .defaultScrollAnchor(.bottom)
            .onChange(of: main.count) { _, _ in
                if nearEnd || main.last?.author == .me { scrollToEnd(proxy) }
            }
            .onChange(of: store.tendTyping) { _, _ in if nearEnd { scrollToEnd(proxy) } }
            .onChange(of: top.reveal) { _, _ in
                withAnimation(.spring(response: 0.5, dampingFraction: 0.86)) { proxy.scrollTo("top", anchor: .top) }
            }
        }
    }

    private var nearEnd: Bool { endY - viewport.maxY < 160 }

    private func scrollToEnd(_ proxy: ScrollViewProxy) {
        withAnimation(.spring(response: 0.45, dampingFraction: 0.85)) { proxy.scrollTo("typing", anchor: .bottom) }
    }

    @ViewBuilder
    private var typing: some View {
        if store.tendTyping {
            HStack(alignment: .bottom, spacing: 10) {
                TendMark(size: 30)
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
            // To the room it was said in, while that room is there (its
            // helper may have left it); else to wherever its helper is now.
            Button {
                if let room = store.room(of: message), store.crew(room) != nil { go(room) } else if let single { go(single.id) }
            } label: {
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
    static func rank(_ state: HelperState) -> Int {
        switch state {
        case .needsYou: 0
        case .working: 1
        case .finished: 2
        case .idle: 3
        case .offline: 4
        }
    }

    static func sorted(_ helpers: [Helper]) -> [Helper] {
        helpers.sorted { rank($0.state) < rank($1.state) }
    }
}

/// The top of Tend's room: who needs you, who is working, what finished,
/// how many computers answer. Helpers that need you are listed with what
/// they ask; tap one to go to its room.
struct FleetOverview: View {
    @Environment(ChatStore.self) private var store
    @Environment(\.inspect) private var inspect
    let go: (String) -> Void

    var body: some View {
        let helpers = store.helpers
        let waiting = HelperOrder.sorted(helpers.filter { $0.state == .needsYou })
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                count(helpers.filter { $0.state == .needsYou }.count, String(localized: "need you"), .orange)
                count(helpers.filter { $0.state == .working }.count, String(localized: "working"), Theme.accent)
                count(helpers.filter { $0.state == .finished }.count, String(localized: "finished"), .green)
                Spacer(minLength: 4)
                Button { inspect(.computers) } label: {
                    Label("\(store.computers.filter(\.online).count)/\(store.computers.count)", systemImage: "desktopcomputer")
                        .font(.rounded(.caption, weight: .semibold))
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 8).padding(.vertical, 4)
                        .background(Theme.hairline, in: Capsule())
                }
                .buttonStyle(Squishy())
                .help("Computers online: see each one")
            }
            ForEach(waiting.prefix(3)) { helper in
                Button { go(helper.id) } label: {
                    HStack(spacing: 8) {
                        TendBlob(look: helper.look, mood: helper.state.mood, size: 24, live: false)
                        Text("@\(helper.handle)").font(.rounded(.caption, weight: .bold)).foregroundStyle(Theme.tint(helper.look))
                        Text(helper.question?.firstLine ?? helper.title).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                        Spacer(minLength: 4)
                        Image(systemName: "chevron.right").font(.caption2.weight(.bold)).foregroundStyle(.tertiary)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(Squishy())
            }
        }
        .padding(12)
        .background(Theme.note, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(Theme.hairline))
        .accessibilityElement(children: .contain)
    }

    private func count(_ value: Int, _ label: String, _ color: Color) -> some View {
        HStack(spacing: 4) {
            Text("\(value)").font(.rounded(.subheadline, weight: .bold)).foregroundStyle(value > 0 ? color : .secondary)
            Text(label).font(.caption).foregroundStyle(.secondary)
        }
        .padding(.horizontal, 9).padding(.vertical, 5)
        .background((value > 0 ? color : Color.secondary).opacity(0.1), in: Capsule())
    }

    /// The same in one line, for the header.
    @MainActor
    static func line(_ store: ChatStore) -> String {
        let helpers = store.helpers
        let waiting = helpers.filter { $0.state == .needsYou }.count
        let working = helpers.filter { $0.state == .working }.count
        let online = store.computers.filter(\.online).count
        var parts: [String] = []
        if waiting > 0 { parts.append(String(localized: "\(waiting) need you")) }
        parts.append(String(localized: "\(working) working"))
        parts.append(String(localized: "\(online) computers"))
        return parts.joined(separator: " · ")
    }
}
