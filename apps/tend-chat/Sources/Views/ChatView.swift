// Tend's room: what you ask Tend, Tend's answers and the helpers'
// questions. Their results stay in their rooms; one card at the top says
// which sessions have news, one line each, updated in place.
import SwiftUI

// MARK: Tend's room

/// Tend's room: what you ask Tend, Tend's answers, and helpers' questions
/// (answer them right here). Under the overview, each session's news in
/// one line that leads to its room.
struct TendRoom: View {
    @Environment(ChatStore.self) private var store
    let go: (String) -> Void
    var top = RoomTop(headerHeight: 0, inset: 0, reveal: 0, tucked: { _ in })
    /// The first message not read when the room opened.
    var unreadFrom: String? = nil
    @State private var viewport: CGRect = .zero
    /// Where the end of the conversation is on screen (∞ when far away):
    /// new messages scroll into view only if you were already near it.
    @State private var endY: CGFloat = .infinity
    @State private var runs = NoteRuns.Memo(foldWaiting: true)
    /// Told, while the end of the conversation is on screen, the number
    /// (ChatMessage.seq) of the last message there; nil when it is not.
    var atEnd: (Int?) -> Void = { _ in }

    var body: some View {
        #if os(macOS)
        let _ = ChatPerformanceBench.count("TendRoom.body")
        #endif
        let main = store.mainMessages
        // Like notes in a row ("lost touch" per helper) as one line; the
        // same messages give the same rows without another pass.
        let rows = runs.rows(main, unreadFrom: unreadFrom, unreadNow: store.news[ChatHome.tend]?.firstUnread)
        ScrollViewReader { proxy in
            ScrollView {
                VStack(spacing: 0) {
                    LazyVStack(alignment: .leading, spacing: 14) {
                    // In the lazy stack: the room opens at its end, and the card
                    // at the top (a row per helper) is built and drawn when
                    // scrolled to. Paddings keep the spacing it had above it.
                    VStack(spacing: 10) {
                        RoomHeading(room: nil)
                        FleetOverview(go: go)
                        SessionNews(go: go)
                    }
                        .tucks(top)
                        .id("top")
                        .padding(.top, -4)
                        .padding(.bottom, -2)
                        ForEach(rows) { row in
                            // One view per row (see CrewRoom).
                            switch row {
                            case .message(let message):
                                VStack(alignment: .leading, spacing: 14) {
                                    if message.id == unreadFrom { UnreadLine() }
                                    TendRoomRow(message: message, go: go)
                                }
                                .id(message.id)
                                .transition(.messageArrival(mine: message.author == .me))
                            case .notes(let run):
                                VStack(alignment: .leading, spacing: 14) {
                                    // A run starts at the first unread, never spans it.
                                    if run.messages.first?.id == unreadFrom { UnreadLine() }
                                    NoteRunRow(run: run, go: go).equatable()
                                }
                                .id(run.id)
                                .transition(.messageArrival(mine: false))
                            }
                        }
                        typing.id("typing")
                        Color.clear.frame(height: 1)
                            .onGeometryChange(for: EndMark.self) { EndMark(y: $0.frame(in: .named(RoomSpace.name)).minY, last: main.last?.seq) } action: { mark in
                                endY = mark.y; endShown.last = mark.last; checkEnd()
                            }
                            .onDisappear { endY = .infinity; checkEnd() }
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
            .softTopScrollEdge()
            // Only how high it is and where: a swipe moving the room sideways
            // does not redraw it.
            .onGeometryChange(for: CGRect.self) { proxy in
                let frame = proxy.frame(in: .named(RoomSpace.name))
                return CGRect(x: 0, y: frame.minY, width: 0, height: frame.height)
            } action: { viewport = $0; checkEnd() }
            .scrollDismissesKeyboard(.interactively)
            .defaultScrollAnchor(.bottom)
            .onChange(of: main.count) { _, _ in
                if nearEnd || main.last?.author == .me { scrollToEnd(proxy) }
            }
            .onChange(of: store.tendTyping) { _, _ in if nearEnd { scrollToEnd(proxy) } }
            .task(id: unreadFrom) {
                // The first unread may sit inside a folded run: go to the run.
                guard let unreadFrom else { return }
                let row = rows.first { if case .notes(let run) = $0 { run.contains(unreadFrom) } else { false } }
                proxy.scrollTo(row?.id ?? unreadFrom, anchor: .top)
            }
            .onChange(of: top.reveal) { _, _ in
                withAnimation(.spring(response: 0.5, dampingFraction: 0.86)) { proxy.scrollTo("top", anchor: .top) }
            }
        }
        .coordinateSpace(.named(RoomSpace.name))
        .roomTopEdge(inset: top.inset)
    }

    private var nearEnd: Bool { endY - viewport.maxY < 160 }
    /// The end is on screen (laid out, not just near). Worked out as the
    /// geometry changes, never in body: reading it there would redraw the
    /// room on every scroll step.
    private var seesEnd: Bool { viewport.height > 0 && endY.isFinite && endY >= viewport.minY && endY <= viewport.maxY + 8 }
    @State private var endShown = EndInView()

    private func checkEnd() {
        let now = seesEnd ? endShown.last ?? 0 : nil
        guard now != endShown.reported else { return }
        endShown.reported = now
        atEnd(now)
    }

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
            MessageRow(message: message, onReply: reply, onOpen: go).equatable()
                // On its way: the bubble slides off toward the helper's room.
                .transition(.asymmetric(insertion: .opacity, removal: .offset(x: 260).combined(with: .opacity).combined(with: .scale(scale: 0.7, anchor: .trailing))))
        case .helper(let id) where message.kind == .note:
            NewsLine(message: message, helperID: id, go: go)
        case .helper(let id):
            NewsCard(message: message, helperID: id, go: go)
        default:
            MessageRow(message: message, onReply: reply, onOpen: go).equatable()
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
            // To the room it was said in (open, or ended and kept to read),
            // else to wherever its helper is now; the window decides what
            // can open.
            Button {
                if let room = store.room(of: message) { go(room) } else if let single { go(single.id) }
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
                                .foregroundStyle(.primary)
                            if let helper {
                                Text(helper.host).font(.caption2).foregroundStyle(.secondary)
                            }
                            Text(shortAge(message.at)).font(.caption2).foregroundStyle(.tertiary)
                            Spacer(minLength: 4)
                            Image(systemName: "chevron.right").font(.caption2.weight(.bold)).foregroundStyle(.tertiary)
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
        // Neutral, so a screenful of questions is not a wall of colours;
        // a question is ringed in the one colour for "needs you".
        .background(Theme.note, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(asking ? Color.orange.opacity(0.45) : Theme.hairline, lineWidth: 1))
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

/// Like notes from Tend in a row, as one quiet line ("Lost touch with
/// rtzr · 15 helpers…"); it unfolds to say which helpers.
struct NoteRunRow: View, Equatable {
    @Environment(ChatStore.self) private var store
    let run: NoteRun
    /// Opens a helper's room (the waiting ones are buttons when open).
    var go: (String) -> Void = { _ in }
    @State private var open = false

    nonisolated static func == (lhs: NoteRunRow, rhs: NoteRunRow) -> Bool { lhs.run == rhs.run }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            // One clock for the age on screen and the one VoiceOver reads.
            TimelineView(.everyMinute) { context in
                folder(now: context.date)
            }
            if open {
                if run.kind == .waiting {
                    waiting
                        .padding(.leading, 24)
                        .transition(.opacity)
                } else {
                    Text(run.handles.map { "@\($0)" }.joined(separator: "  "))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                        .padding(.leading, 24)
                        .transition(.opacity)
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(Theme.note, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .padding(.trailing, 24)
    }

    /// One button per waiting helper, to its room.
    private var waiting: some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(run.helperIDs, id: \.self) { id in
                let helper = store.helper(id)
                let look = helper?.look ?? .seeded(id)
                Button { go(id) } label: {
                    HStack(spacing: 8) {
                        TendBlob(look: look, mood: helper?.state.mood ?? .sleeping, size: 18, live: false)
                        // A helper since gone keeps its own name: its id.
                        Text(helper.map { "@\($0.handle)" } ?? id)
                            .font(.rounded(.caption, weight: .bold))
                            .foregroundStyle(Theme.tint(look))
                        if let helper {
                            Text(helper.host).font(.caption2).foregroundStyle(.secondary)
                        }
                        Spacer(minLength: 4)
                        Image(systemName: "chevron.right").font(.caption2.weight(.bold)).foregroundStyle(.tertiary)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityHint(Text("Opens its room"))
            }
        }
    }

    private func folder(now: Date) -> some View {
        let age = shortAge(run.at, now: now)
        return Button {
            withAnimation(.spring(response: 0.35, dampingFraction: 0.85)) { open.toggle() }
        } label: {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Image(systemName: symbol)
                    .font(.caption.weight(.semibold))
                    .frame(width: 16)
                Text(run.text)
                    .font(.rounded(.subheadline))
                    .multilineTextAlignment(.leading)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Text(age).font(.caption2).foregroundStyle(.tertiary)
                Image(systemName: "chevron.down")
                    .font(.caption2.weight(.bold))
                    .rotationEffect(.degrees(open ? 180 : 0))
                    .foregroundStyle(.tertiary)
            }
            .foregroundStyle(.secondary)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        // What shows, the time too; folded or open as its value.
        .accessibilityLabel(Text(verbatim: "\(run.text), \(age)"))
        .accessibilityValue(open ? Text("Expanded") : Text("Collapsed"))
        .accessibilityHint(open ? Text("Hides the helpers") : Text("Shows which helpers"))
    }

    private var symbol: String {
        switch run.kind {
        case .lostTouch: "wifi.exclamationmark"
        case .wrappedUp: "checkmark.circle"
        case .waiting: "hourglass"
        }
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
            // In a narrow room (or with large text) the chips go below one
            // another rather than their words breaking mid-word.
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 6) {
                    counts(helpers)
                    Spacer(minLength: 4)
                    computers
                }
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 6) { counts(helpers) }
                    computers
                }
                // Large text: one chip a line, and a chip still too wide
                // for the room (a long translation, big counts) wraps its
                // words rather than being cut.
                VStack(alignment: .leading, spacing: 6) {
                    counts(helpers, wraps: true)
                    computers
                }
            }
            ForEach(waiting.prefix(3)) { helper in
                Button { go(helper.id) } label: {
                    HStack(spacing: 8) {
                        TendBlob(look: helper.look, mood: helper.state.mood, size: 24, live: false)
                        Text("@\(helper.handle)").font(.rounded(.caption, weight: .bold)).foregroundStyle(.primary)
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

    /// One colour, for who needs you; the rest in plain text.
    @ViewBuilder
    private func counts(_ helpers: [Helper], wraps: Bool = false) -> some View {
        count(helpers.filter { $0.state == .needsYou }.count, String(localized: "need you"), alert: true, wraps: wraps)
        count(helpers.filter { $0.state == .working }.count, String(localized: "working"), wraps: wraps)
        count(helpers.filter { $0.state == .finished }.count, String(localized: "finished"), wraps: wraps)
    }

    private var computers: some View {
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

    /// `wraps`: the last layout, where the label may take more lines.
    private func count(_ value: Int, _ label: String, alert: Bool = false, wraps: Bool = false) -> some View {
        let lit = alert && value > 0
        return HStack(spacing: 4) {
            Text("\(value)").font(.rounded(.subheadline, weight: .bold)).foregroundStyle(lit ? Color.orange : value > 0 ? Color.primary : Color.secondary)
                .fixedSize()
            Text(label).font(.caption).foregroundStyle(.secondary)
        }
        .lineLimit(wraps ? nil : 1)
        .fixedSize(horizontal: !wraps, vertical: true)
        .padding(.horizontal, 9).padding(.vertical, 5)
        .background(lit ? Color.orange.opacity(0.12) : Theme.hairline, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        // One element for VoiceOver: "3 need you", not "3", then "need you".
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Text(verbatim: "\(value) \(label)"))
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

/// "New": where what you had not read starts, in a room just opened.
struct UnreadLine: View {
    var body: some View {
        HStack(spacing: 8) {
            Rectangle().fill(Theme.accent.opacity(0.5)).frame(height: 1)
            Text("New Since You Looked").font(.rounded(.caption2, weight: .heavy)).foregroundStyle(Theme.accent)
            Rectangle().fill(Theme.accent.opacity(0.5)).frame(height: 1)
        }
        .padding(.vertical, 2)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("New messages")
    }
}

/// Each session's news in one line, the newest first: what it said last,
/// when, and how much you have not read. One line per session, changed in
/// place as news comes; the order holds while you look at it.
struct SessionNews: View {
    @Environment(ChatStore.self) private var store
    let go: (String) -> Void
    /// The order when the room opened (sessions with news since go on top).
    @State private var order: [String] = []
    @State private var expanded = false

    static let folded = 4

    var body: some View {
        let news = store.news
        let crews = store.crews
        let rooms = store.rooms.filter { news[$0]?.latest != nil && crews[$0] != nil }
        let arranged = arrange(rooms, news)
        let unread = rooms.reduce(0) { $0 + (news[$1]?.unread ?? 0) }
        if !arranged.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    Image(systemName: "tray.full").font(.system(size: 10, weight: .bold))
                    Text("Session News").font(.rounded(.caption, weight: .bold))
                    Spacer(minLength: 4)
                    if unread > 0 {
                        Text(String(localized: "\(unread) new")).font(.rounded(.caption2, weight: .bold))
                    }
                }
                .foregroundStyle(.secondary)
                .padding(.horizontal, 4)
                ForEach(expanded ? arranged : Array(arranged.prefix(Self.folded)), id: \.self) { id in
                    if let crew = crews[id] {
                        Button { go(id) } label: { row(crew, news[id]) }
                            .buttonStyle(Squishy())
                    }
                }
                if arranged.count > Self.folded {
                    Button {
                        withAnimation(.spring(response: 0.4, dampingFraction: 0.85)) { expanded.toggle() }
                    } label: {
                        Text(expanded ? String(localized: "Show fewer") : String(localized: "Show all \(arranged.count)"))
                            .font(.rounded(.caption, weight: .semibold))
                            .foregroundStyle(Theme.accent)
                            .padding(.horizontal, 4)
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(10)
            .background(Theme.note, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(Theme.hairline))
            .onAppear { if order.isEmpty { order = arranged } }
        }
    }

    /// Sessions seen when the room opened keep their place; new ones go on
    /// top, the newest first.
    private func arrange(_ rooms: [String], _ news: [String: ChatStore.RoomNews]) -> [String] {
        let present = Set(rooms)
        let kept = order.filter { present.contains($0) }
        let known = Set(kept)
        let fresh = rooms.filter { !known.contains($0) }
            .sorted { (news[$0]?.latest?.at ?? .distantPast) > (news[$1]?.latest?.at ?? .distantPast) }
        return fresh + kept
    }

    private func row(_ crew: Crew, _ news: ChatStore.RoomNews?) -> some View {
        let unread = news?.unread ?? 0
        let latest = news?.latest
        let speaker: Helper? = {
            if case .helper(let id) = latest?.author { return store.helper(id) }
            return nil
        }()
        return HStack(alignment: .top, spacing: 9) {
            CrewFace(crew: crew, size: 30)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 5) {
                    Text(crew.single.map { "@\($0.handle)" } ?? crew.name)
                        .font(.rounded(.caption, weight: unread > 0 ? .heavy : .bold))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                    Text(crew.host).font(.caption2).foregroundStyle(.secondary)
                    Spacer(minLength: 4)
                    if let at = latest?.at {
                        Text(shortAge(at)).font(.caption2).foregroundStyle(.secondary)
                    }
                    if unread > 0 {
                        Text("\(unread)")
                            .font(.system(size: 10, weight: .semibold).monospacedDigit())
                            .foregroundStyle(crew.waiting > 0 ? Color.white : Color.secondary)
                            .padding(.horizontal, 5)
                            .frame(minWidth: 17, minHeight: 15)
                            .background(crew.waiting > 0 ? Color.orange : Color.primary.opacity(0.09), in: Capsule())
                    }
                }
                Text(line(latest, speaker: crew.single == nil ? speaker : nil))
                    .font(.caption)
                    .foregroundStyle(unread > 0 ? .primary : .secondary)
                    .lineLimit(1)
                    .multilineTextAlignment(.leading)
            }
        }
        .padding(.horizontal, 4)
        .padding(.vertical, 5)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
        .accessibilityHint("Opens the session")
    }

    private func line(_ message: ChatMessage?, speaker: Helper?) -> String {
        guard let message else { return "" }
        var text = message.shown.plain.firstLine ?? message.shown.plain
        if let speaker { text = "@\(speaker.handle): \(text)" }
        if let attachment = message.attachments.first {
            switch attachment.kind {
            case .pullRequest(_, _, let number): text += " · #\(number)"
            default: break
            }
        }
        return text
    }
}
