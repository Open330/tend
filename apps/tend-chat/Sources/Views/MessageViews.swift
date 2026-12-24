// One message in a chat, in the main chat or in a helper's thread.
import SwiftUI

struct MessageRow: View, Equatable {
    /// A row changes with its message: what it reads from the store is
    /// observed on its own, and its actions do the same whoever made them.
    /// (The room around it is redrawn when any helper changes.)
    nonisolated static func == (lhs: MessageRow, rhs: MessageRow) -> Bool {
        lhs.message == rhs.message && lhs.inThread == rhs.inThread && lhs.namesSpeakers == rhs.namesSpeakers
            && lhs.readOnly == rhs.readOnly
    }

    let message: ChatMessage
    /// In a helper's thread: no "Reply"/"Open thread", no helper name.
    var inThread = false
    /// In a room with several helpers: who said it and who it went to
    /// still show.
    var namesSpeakers = false
    /// In a session that ended: nothing here answers or sends again
    /// (its helper may be somewhere else now); attachments still open.
    var readOnly = false
    var onReply: (String) -> Void = { _ in }
    var onOpen: (String) -> Void = { _ in }

    @Environment(ChatStore.self) private var store
    @Environment(\.roomLook) private var roomLook
    @State private var hovering = false
    @State private var expanded = false

    var body: some View {
        #if os(macOS)
        let _ = ChatPerformanceBench.count("MessageRow.body")
        #endif
        if message.kind == .divider {
            NewLine(text: message.shown)
        } else {
            row
        }
    }

    @ViewBuilder
    private var row: some View {
        switch message.author {
        case .me: mine
        case .tend: theirs(look: .tend, mood: .calm, name: "Tend", helperID: nil)
        case .helper(let id):
            let helper = store.helper(id)
            theirs(look: helper?.look ?? .seeded(id), mood: helper?.state.mood ?? .sleeping, name: helper.map { "@\($0.handle)" } ?? String(localized: "a helper"), helperID: id)
        }
    }

    // MARK: Mine

    private var mine: some View {
        VStack(alignment: .trailing, spacing: 4) {
            if !inThread || namesSpeakers, !message.recipients.isEmpty {
                HStack(spacing: 4) {
                    Image(systemName: message.replyTo == nil ? "at" : "arrowshape.turn.up.left.fill").font(.system(size: 9, weight: .bold))
                    Text(recipientLine)
                }
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)
            }
            Text(Self.markdown(message.text))
                .font(.rounded(.body))
                .foregroundStyle(.white)
                .padding(.horizontal, 14).padding(.vertical, 9)
                .background(roomLook.map(Theme.mine) ?? Theme.mine, in: BubbleShape(mine: true))
                .textSelection(.enabled)
            if !message.delivery.isEmpty {
                HStack(spacing: 3) {
                    Image(systemName: deliveryFailed ? "exclamationmark.circle.fill" : deliveredAll ? "checkmark.circle.fill" : "clock")
                        .contentTransition(.symbolEffect(.replace))
                    Text(deliveryLine).contentTransition(.opacity)
                }
                .font(.caption2)
                .foregroundStyle(deliveryFailed ? Color.red : deliveredAll ? Theme.accent : Color.secondary)
                .animation(.snappy, value: deliveryLine)
                if let provenance = Provenance.summary(message.recipients.map { message.provenance?[$0] }) {
                    ProvenanceLine(provenance: provenance, hub: store.hubName)
                }
                if deliveryFailed, !readOnly {
                    Button { store.retry(message.id) } label: { Label("Try Again", systemImage: "arrow.clockwise") }
                        .font(.rounded(.caption, weight: .semibold))
                        .buttonStyle(Squishy())
                        .foregroundStyle(Theme.accent)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.leading, 56)
    }

    /// Whether the computer took it as the person's own command: quiet
    /// when it did, orange when it did not.
    private struct ProvenanceLine: View {
        let provenance: Provenance
        let hub: String?

        var body: some View {
            let label = provenance.label(hub: hub)
            HStack(spacing: 3) {
                Image(systemName: symbol).contentTransition(.symbolEffect(.replace))
                Text(label).contentTransition(.opacity)
            }
            .font(.caption2)
            .foregroundStyle(provenance.status == .unverified ? Color.orange : Color.secondary)
            .lineLimit(2)
            .multilineTextAlignment(.trailing)
            .help(provenance.hint ?? label)
            .accessibilityElement(children: .combine)
            .accessibilityHint(provenance.hint ?? "")
            .animation(.snappy, value: label)
        }

        private var symbol: String {
            switch provenance.status {
            case .pending: "ellipsis"
            case .verified: "checkmark.seal"
            case .unverified: "exclamationmark.shield"
            }
        }
    }

    private var recipientLine: String {
        let handles = message.recipients.compactMap { store.helper($0).map { "@\($0.handle)" } }
        if handles.count > 3 { return String(localized: "to \(handles.count) helpers") }
        return String(localized: "to \(handles.joined(separator: ", "))")
    }

    private var deliveredAll: Bool { message.delivery.values.allSatisfy { $0 == .delivered } }

    private var deliveryFailed: Bool {
        message.delivery.values.contains { if case .failed = $0 { true } else { false } }
    }

    private var deliveryLine: String {
        let states = Array(message.delivery.values)
        if states.count == 1 { return states[0].label }
        let delivered = states.filter { $0 == .delivered }.count
        if let failed = states.first(where: { if case .failed = $0 { true } else { false } }) { return failed.label }
        return String(localized: "Delivered to \(delivered) of \(states.count)")
    }

    // MARK: Theirs

    private func theirs(look: BlobLook, mood: BlobMood, name: String, helperID: String?) -> some View {
        HStack(alignment: .top, spacing: 10) {
            if let helperID {
                InteractiveBlob(look: look, mood: mood, size: 34, phase: look.hue, live: false) { onOpen(helperID) }
            } else {
                TendMark(size: 32).padding(1)
            }
            VStack(alignment: .leading, spacing: 6) {
                if !inThread || helperID == nil || namesSpeakers {
                    HStack(spacing: 6) {
                        Text(name).font(.rounded(.caption, weight: .bold)).foregroundStyle(helperID == nil ? Color.primary : Theme.tint(look))
                        // In a room its heading says the computer and each
                        // helper's state; repeating them on every message is noise.
                        if !inThread, let helperID, let helper = store.helper(helperID) {
                            Text("\(helper.host) · \(helper.state.label)").font(.caption2).foregroundStyle(.secondary)
                        }
                        // Ticks on its own: the row redraws only when its message changes.
                        TimelineView(.everyMinute) { context in
                            Text(shortAge(message.at, now: context.date)).font(.caption2).foregroundStyle(.tertiary)
                        }
                    }
                }
                bubble(look: look, helperID: helperID)
                ForEach(message.attachments) { attachment in
                    // In a room, screens and terminals are a tap away in
                    // the side panel instead of filling the conversation.
                    if inThread, attachment.opensBeside {
                        AttachmentChip(attachment: attachment, look: look)
                    } else {
                        AttachmentView(attachment: attachment, compact: !inThread)
                    }
                }
                cards(helperID: helperID)
                #if os(iOS)
                if let helperID, !inThread, message.kind != .note { actions(helperID) }
                #endif
            }
            Spacer(minLength: 24)
        }
        .contentShape(Rectangle())
        #if os(macOS)
        // On the Mac the actions float over the row's corner on hover,
        // taking no room when the pointer is elsewhere.
        .overlay(alignment: .topTrailing) {
            if let helperID, !inThread, message.kind != .note, hovering {
                actions(helperID)
                    .padding(4)
                    .background(.regularMaterial, in: Capsule())
                    .transition(.scale(scale: 0.8, anchor: .topTrailing).combined(with: .opacity))
            }
        }
        .onHover { inside in withAnimation(.spring(response: 0.25, dampingFraction: 0.8)) { hovering = inside } }
        #endif
        .contextMenu {
            if let helperID {
                Button { onReply(helperID) } label: { Label("Reply", systemImage: "arrowshape.turn.up.left") }
                Button { onOpen(helperID) } label: { Label("Open Thread", systemImage: "bubble.left.and.bubble.right") }
            }
            Button { copy(message.shown) } label: { Label("Copy", systemImage: "doc.on.doc") }
        }
    }

    @ViewBuilder
    private func bubble(look: BlobLook, helperID: String?) -> some View {
        let isNote = message.kind == .note
        // In the main chat a long report shows its start; the rest unfolds
        // in place (or reads in full in the thread).
        // In a room a long report folds too, further down.
        let folds = !expanded && (inThread ? Self.isVeryLong(message.shown) : Self.isLong(message.shown))
        VStack(alignment: .leading, spacing: 6) {
            Text(Self.markdown(message.shown))
                .lineLimit(folds ? (inThread ? 14 : 6) : nil)
            if folds {
                Button {
                    withAnimation(.spring(response: 0.4, dampingFraction: 0.85)) { expanded = true }
                } label: {
                    Text("Show more").font(.rounded(.caption, weight: .semibold)).foregroundStyle(Theme.tint(look))
                }
                .buttonStyle(.plain)
            }
        }
            .font(isNote ? .rounded(.subheadline) : .rounded(.body))
            .foregroundStyle(isNote ? .secondary : .primary)
            .padding(.horizontal, 14).padding(.vertical, 9)
            .background(isNote ? Theme.note : helperID != nil ? roomLook.map(Theme.roomBubble) ?? Theme.bubble : Theme.bubble, in: BubbleShape(mine: false))
            .overlay {
                if case .question = message.kind {
                    BubbleShape(mine: false).stroke(Color.orange.opacity(0.7), lineWidth: 1.5)
                }
            }
            .textSelection(.enabled)
    }

    private func actions(_ helperID: String) -> some View {
        HStack(spacing: 6) {
            ActionPill(title: String(localized: "Reply"), symbol: "arrowshape.turn.up.left.fill") { onReply(helperID) }
            ActionPill(title: String(localized: "Thread"), symbol: "bubble.left.and.bubble.right.fill") { onOpen(helperID) }
        }
    }

    private var isQuestion: Bool {
        if case .question = message.kind { true } else { false }
    }

    @ViewBuilder
    private func cards(helperID: String?) -> some View {
        switch message.kind {
        case .roster(let ids):
            RosterCard(helperIDs: ids, open: onOpen, limit: 4)
        case .question(let options) where !options.isEmpty:
            ChoiceChips(options: options, chosen: message.answered) { store.answer($0, to: message.id) }
                .disabled(readOnly)
        case .chooseWhere(_, let computers):
            ChoiceChips(options: computers, chosen: message.answered, symbol: "desktopcomputer") { store.choose($0, for: message.id) }
        case .chooseProject(_, let computer, let projects, let more):
            ProjectChoice(computer: computer, projects: projects, searchable: more == true, chosen: message.answered) { store.chooseProject($0, for: message.id) }
        default:
            EmptyView()
        }
    }

    /// Parsed once per text: parsing on every redraw made scrolling stutter.
    private static var parsed: [String: AttributedString] = [:]

    static func markdown(_ text: String) -> AttributedString {
        if let hit = parsed[text] { return hit }
        let value = (try? AttributedString(markdown: text, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))) ?? AttributedString(text)
        if parsed.count > 600 { parsed.removeAll(keepingCapacity: true) }
        parsed[text] = value
        return value
    }

    static func isLong(_ text: String) -> Bool {
        text.count > 420 || text.reduce(0) { $1 == "\n" ? $0 + 1 : $0 } > 7
    }

    /// Long even for a room, where reports are read in full.
    static func isVeryLong(_ text: String) -> Bool {
        text.count > 1_200 || text.reduce(0) { $1 == "\n" ? $0 + 1 : $0 } > 16
    }

    private func copy(_ text: String) {
        #if canImport(UIKit)
        UIPasteboard.general.string = text
        #else
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        #endif
    }
}

/// The folders a new task may start in: the first ones as chips, and a
/// search for the rest when that computer has more.
struct ProjectChoice: View {
    let computer: String
    let projects: [String]
    let searchable: Bool
    let chosen: String?
    let pick: (String) -> Void
    @Environment(ChatStore.self) private var store
    @State private var name = ""
    /// What the search found; nil: not searching.
    @State private var found: [String]?
    @State private var note: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ChoiceChips(options: chosen == nil ? found ?? projects : projects, chosen: chosen, symbol: "folder", pick: pick)
            if searchable, chosen == nil {
                TextField("Find another folder", text: $name)
                    .textFieldStyle(.roundedBorder)
                    .autocorrectionDisabled()
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    #endif
                    .frame(maxWidth: 320)
                    .accessibilityIdentifier("projectSearch")
                if let note {
                    Text(note).font(.rounded(.caption)).foregroundStyle(.secondary)
                }
            }
        }
        .task(id: name) { await search() }
    }

    private func search() async {
        let wanted = name.trimmingCharacters(in: .whitespacesAndNewlines)
        note = nil
        guard !wanted.isEmpty else { found = nil; return }
        // The last name's matches are not this one's.
        found = []
        do {
            try await Task.sleep(for: .milliseconds(300))
            let answer = try await store.findProjects(wanted, on: computer)
            guard !Task.isCancelled else { return }
            found = answer.projects
            if answer.projects.isEmpty {
                note = String(localized: "No folder on \(computer) matches.")
            } else if answer.more {
                note = String(localized: "More folders match. Type more of the name.")
            }
        } catch {
            guard !Task.isCancelled else { return }
            note = error.localizedDescription
        }
    }
}

struct ChoiceChips: View {
    let options: [String]
    let chosen: String?
    var symbol: String?
    let pick: (String) -> Void
    @State private var appeared = false

    var body: some View {
        FlowLayout(spacing: 6) {
            ForEach(Array(options.enumerated()), id: \.element) { index, option in
                let isChosen = chosen == option
                Button {
                    withAnimation(.spring(response: 0.35, dampingFraction: 0.6)) { pick(option) }
                } label: {
                    HStack(spacing: 5) {
                        if let symbol { Image(systemName: symbol).font(.caption) }
                        Text(option).font(.rounded(.subheadline, weight: .semibold))
                        if isChosen { Image(systemName: "checkmark").font(.caption.weight(.bold)) }
                    }
                    .padding(.horizontal, 12).padding(.vertical, 7)
                    .foregroundStyle(isChosen ? .white : Theme.accent)
                    .background(isChosen ? AnyShapeStyle(Theme.accent) : AnyShapeStyle(Theme.accent.opacity(0.12)), in: Capsule())
                }
                // Not .disabled: that would grey the chosen one out too.
                .buttonStyle(Squishy())
                .allowsHitTesting(chosen == nil)
                .opacity(chosen != nil && !isChosen ? 0.4 : 1)
                .scaleEffect(chosen != nil && !isChosen ? 0.94 : 1)
                // Chips pop in one after another.
                .scaleEffect(appeared ? 1 : 0.5)
                .opacity(appeared ? 1 : 0)
                .animation(.spring(response: 0.4, dampingFraction: 0.62).delay(Double(index) * 0.06), value: appeared)
            }
        }
        .tendFeedback(.selection, trigger: chosen)
        .onAppear { appeared = true }
    }
}

/// A bubble with one small corner on the speaker's side.
struct BubbleShape: Shape {
    let mine: Bool
    func path(in rect: CGRect) -> Path {
        let big: CGFloat = 18
        let small: CGFloat = 6
        return Path(roundedRect: rect, cornerRadii: RectangleCornerRadii(
            topLeading: mine ? big : small, bottomLeading: big, bottomTrailing: mine ? small : big, topTrailing: big
        ))
    }
}

/// Lays children out in rows, wrapping.
struct FlowLayout: Layout {
    var spacing: CGFloat = 6

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? .infinity
        var x: CGFloat = 0, y: CGFloat = 0, row: CGFloat = 0, widest: CGFloat = 0
        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if x + size.width > width, x > 0 { y += row + spacing; x = 0; row = 0 }
            x += size.width + spacing
            row = max(row, size.height)
            widest = max(widest, x - spacing)
        }
        return CGSize(width: widest, height: y + row)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var x = bounds.minX, y = bounds.minY, row: CGFloat = 0
        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if x + size.width > bounds.maxX, x > bounds.minX { y += row + spacing; x = bounds.minX; row = 0 }
            subview.place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(size))
            x += size.width + spacing
            row = max(row, size.height)
        }
    }
}


/// Presses in and springs back: every tappable thing in the chat.
struct Squishy: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed ? 0.9 : 1)
            .animation(.spring(response: 0.25, dampingFraction: 0.5), value: configuration.isPressed)
    }
}

/// A small rounded action under a helper's message.
struct ActionPill: View {
    let title: String
    let symbol: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 4) {
                Image(systemName: symbol).font(.system(size: 9, weight: .bold))
                Text(title).font(.rounded(.caption2, weight: .semibold))
            }
            .foregroundStyle(.secondary)
            .padding(.horizontal, 9).padding(.vertical, 5)
            .background(Theme.note, in: Capsule())
        }
        .buttonStyle(Squishy())
    }
}

/// Tend's "here is everyone" answer: a row per helper, tap to open.
struct RosterCard: View {
    let helperIDs: [String]
    let open: (String) -> Void
    /// Past this many rows the rest opens beside the chat: a long list
    /// would push the conversation away.
    var limit: Int? = nil
    @Environment(ChatStore.self) private var store
    @Environment(\.inspect) private var inspect

    var body: some View {
        let all = helperIDs.compactMap { store.helper($0) }
        let shown = limit.map { Array(all.prefix($0)) } ?? all
        VStack(spacing: 0) {
            ForEach(Array(shown.enumerated()), id: \.element.id) { index, helper in
                Button { open(helper.id) } label: {
                    HStack(spacing: 10) {
                        TendBlob(look: helper.look, mood: helper.state.mood, size: 30, phase: helper.look.hue, live: false)
                        VStack(alignment: .leading, spacing: 1) {
                            Text("@\(helper.handle)").font(.rounded(.subheadline, weight: .semibold)).foregroundStyle(Theme.tint(helper.look))
                            Text(helper.title).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                        }
                        Spacer(minLength: 8)
                        Text(helper.state.label)
                            .font(.rounded(.caption2, weight: .bold))
                            .foregroundStyle(helper.state == .needsYou ? Color.orange : Color.secondary)
                            .padding(.horizontal, 8).padding(.vertical, 3)
                            .background((helper.state == .needsYou ? Color.orange : Color.secondary).opacity(0.12), in: Capsule())
                    }
                    .padding(.horizontal, 12).padding(.vertical, 8)
                    .contentShape(Rectangle())
                }
                .buttonStyle(Squishy())
                if index < shown.count - 1 { Divider().padding(.leading, 52).opacity(0.5) }
            }
            if all.count > shown.count || limit != nil {
                Divider().opacity(0.5)
                Button { inspect(.status) } label: {
                    HStack(spacing: 4) {
                        Text(all.count > shown.count ? String(localized: "See all \(all.count)") : String(localized: "Open beside the chat"))
                        Image(systemName: "sidebar.right")
                    }
                    .font(.rounded(.caption, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 8)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
        .background(Theme.bubble, in: RoundedRectangle(cornerRadius: 16))
        .frame(maxWidth: 360)
    }
}

/// "While you were away": where the news since your last visit starts.
struct NewLine: View {
    let text: String

    var body: some View {
        HStack(spacing: 10) {
            Rectangle().fill(Theme.accent.opacity(0.35)).frame(height: 1)
            Text(text)
                .font(.rounded(.caption, weight: .bold))
                .foregroundStyle(Theme.accent)
                .fixedSize()
            Rectangle().fill(Theme.accent.opacity(0.35)).frame(height: 1)
        }
        .padding(.vertical, 6)
        .accessibilityAddTraits(.isHeader)
    }
}
