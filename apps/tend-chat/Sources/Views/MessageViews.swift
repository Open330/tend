// One message in a chat, in the main chat or in a helper's thread.
import SwiftUI

struct MessageRow: View {
    let message: ChatMessage
    /// In a helper's thread: no "Reply"/"Open thread", no helper name.
    var inThread = false
    var onReply: (String) -> Void = { _ in }
    var onOpen: (String) -> Void = { _ in }

    @Environment(ChatStore.self) private var store

    var body: some View {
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
            if !inThread, !message.recipients.isEmpty {
                HStack(spacing: 4) {
                    Image(systemName: message.replyTo == nil ? "at" : "arrowshape.turn.up.left.fill").font(.system(size: 9, weight: .bold))
                    Text(recipientLine)
                }
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)
            }
            Text(markdown(message.text))
                .font(.rounded(.body))
                .foregroundStyle(.white)
                .padding(.horizontal, 14).padding(.vertical, 9)
                .background(Theme.mine, in: BubbleShape(mine: true))
                .textSelection(.enabled)
            if !message.delivery.isEmpty {
                Text(deliveryLine).font(.caption2).foregroundStyle(deliveryFailed ? .red : .secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.leading, 56)
    }

    private var recipientLine: String {
        let handles = message.recipients.compactMap { store.helper($0).map { "@\($0.handle)" } }
        if handles.count > 3 { return String(localized: "to \(handles.count) helpers") }
        return String(localized: "to \(handles.joined(separator: ", "))")
    }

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
            Button { if let helperID { onOpen(helperID) } } label: {
                TendBlob(look: look, mood: mood, size: 34, phase: look.hue)
            }
            .buttonStyle(.plain)
            .disabled(helperID == nil)
            VStack(alignment: .leading, spacing: 6) {
                if !inThread || helperID == nil {
                    HStack(spacing: 6) {
                        Text(name).font(.rounded(.caption, weight: .bold)).foregroundStyle(helperID == nil ? Theme.accent : Theme.tint(look))
                        if let helperID, let helper = store.helper(helperID) {
                            Text("\(helper.host) · \(helper.state.label)").font(.caption2).foregroundStyle(.secondary)
                        }
                        Text(shortAge(message.at)).font(.caption2).foregroundStyle(.tertiary)
                    }
                }
                bubble(look: look, helperID: helperID)
                ForEach(message.attachments) { AttachmentView(attachment: $0, compact: !inThread) }
                cards(helperID: helperID)
                if let helperID, !inThread {
                    HStack(spacing: 14) {
                        Button { onReply(helperID) } label: { Label("Reply", systemImage: "arrowshape.turn.up.left") }
                        Button { onOpen(helperID) } label: { Label("Thread", systemImage: "bubble.left.and.bubble.right") }
                    }
                    .labelStyle(.titleAndIcon)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
                    .buttonStyle(.plain)
                }
            }
            Spacer(minLength: 24)
        }
        .contextMenu {
            if let helperID {
                Button { onReply(helperID) } label: { Label("Reply", systemImage: "arrowshape.turn.up.left") }
                Button { onOpen(helperID) } label: { Label("Open Thread", systemImage: "bubble.left.and.bubble.right") }
            }
            Button { copy(message.text) } label: { Label("Copy", systemImage: "doc.on.doc") }
        }
    }

    @ViewBuilder
    private func bubble(look: BlobLook, helperID: String?) -> some View {
        let isNote = message.kind == .note
        Text(markdown(message.text))
            .font(isNote ? .rounded(.subheadline) : .rounded(.body))
            .foregroundStyle(isNote ? .secondary : .primary)
            .padding(.horizontal, 14).padding(.vertical, 9)
            .background(isNote ? AnyShapeStyle(Theme.hairline.opacity(0.6)) : AnyShapeStyle(Theme.bubble), in: BubbleShape(mine: false))
            .overlay {
                if case .question = message.kind {
                    BubbleShape(mine: false).stroke(Color.orange.opacity(0.7), lineWidth: 1.5)
                }
            }
            .textSelection(.enabled)
    }

    @ViewBuilder
    private func cards(helperID: String?) -> some View {
        switch message.kind {
        case .question(let options) where !options.isEmpty:
            ChoiceChips(options: options, chosen: message.answered) { store.answer($0, to: message.id) }
        case .chooseWhere(_, let computers):
            ChoiceChips(options: computers, chosen: message.answered, symbol: "desktopcomputer") { store.choose($0, for: message.id) }
        default:
            EmptyView()
        }
    }

    private func markdown(_ text: String) -> AttributedString {
        (try? AttributedString(markdown: text, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))) ?? AttributedString(text)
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

struct ChoiceChips: View {
    let options: [String]
    let chosen: String?
    var symbol: String?
    let pick: (String) -> Void

    var body: some View {
        FlowLayout(spacing: 6) {
            ForEach(options, id: \.self) { option in
                let isChosen = chosen == option
                Button { pick(option) } label: {
                    HStack(spacing: 5) {
                        if let symbol { Image(systemName: symbol).font(.caption) }
                        Text(option).font(.rounded(.subheadline, weight: .semibold))
                        if isChosen { Image(systemName: "checkmark").font(.caption.weight(.bold)) }
                    }
                    .padding(.horizontal, 12).padding(.vertical, 7)
                    .foregroundStyle(isChosen ? .white : Theme.accent)
                    .background(isChosen ? AnyShapeStyle(Theme.accent) : AnyShapeStyle(Theme.accent.opacity(0.12)), in: Capsule())
                }
                .buttonStyle(.plain)
                // Not .disabled: that would grey the chosen one out too.
                .allowsHitTesting(chosen == nil)
                .opacity(chosen != nil && !isChosen ? 0.45 : 1)
            }
        }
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
