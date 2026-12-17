// A room: one tmux session and the helpers (windows) in it, in the room's
// colour, under a card that says what each is doing (tend's recap when it
// has one). Their screens open from the header, beside the chat.
// Messages you sent them from Tend's room land here too.
import SwiftUI

struct CrewRoom: View {
    let crewID: String
    var go: (String) -> Void = { _ in }
    var top = RoomTop(headerHeight: 0, inset: 0, reveal: 0, tucked: { _ in })
    /// The first message not read when the room opened.
    var unreadFrom: String? = nil
    @State private var viewport: CGRect = .zero
    /// Where the end of the conversation is on screen (∞ when far away):
    /// new messages scroll into view only if you were already near it.
    @State private var endY: CGFloat = .infinity
    @State private var runs = NoteRuns.Memo()
    /// Told, while the end of the conversation is on screen, the number
    /// (ChatMessage.seq) of the last message there; nil when it is not.
    var atEnd: (Int?) -> Void = { _ in }
    @Environment(ChatStore.self) private var store

    var body: some View {
        #if os(macOS)
        let _ = ChatPerformanceBench.count("CrewRoom.body")
        #endif
        let crew = store.crew(crewID)
        let look = crew?.look ?? .seeded(crewID)
        let target = crew.flatMap { store.target(in: $0) }
        // An ended session keeps its conversation, to read.
        let thread = store.messages(inRoom: crewID)
        // A computer going away is one line here, not one per window.
        let rows = runs.rows(thread)
        let several = (crew?.members.count ?? 0) > 1
        let working = crew?.members.filter { $0.state == .working } ?? []
        ScrollViewReader { proxy in
            ScrollView {
                VStack(spacing: 0) {
                    LazyVStack(alignment: .leading, spacing: 16) {
                    // In the lazy stack: the room opens at its end, and the card
                    // at the top (a row per helper) is built and drawn when
                    // scrolled to. Paddings keep the spacing it had above it.
                    VStack(spacing: 10) {
                        RoomHeading(room: crewID)
                        if let crew {
                            if let one = crew.single { SummaryCard(helper: one) } else { CrewCard(crew: crew, target: target?.id) }
                        } else {
                            Label("This session has ended.", systemImage: "moon.zzz")
                                .font(.callout).foregroundStyle(.secondary).frame(maxWidth: .infinity).padding()
                        }
                    }
                    .tucks(top)
                    .id("top")
                    .padding(.top, -4)
                    .padding(.bottom, -4)
                        ForEach(rows) { row in
                            // One view per row, the unread line inside it: a
                            // lazy stack counts its rows without building
                            // every message's views on each layout.
                            switch row {
                            case .message(let message):
                                VStack(alignment: .leading, spacing: 16) {
                                    if message.id == unreadFrom { UnreadLine() }
                                    MessageRow(message: message, inThread: true, namesSpeakers: several, readOnly: crew == nil, onOpen: go)
                                        .equatable()
                                }
                                .id(message.id)
                                .transition(.messageArrival(mine: message.author == .me))
                            case .notes(let run):
                                NoteRunRow(run: run).equatable()
                                    .id(run.id)
                                    .transition(.messageArrival(mine: false))
                            }
                        }
                        if let first = working.first {
                            HStack(alignment: .bottom, spacing: 10) {
                                HStack(spacing: -10) {
                                    // Still faces: the bubble beside them already moves.
                                    ForEach(working.prefix(3)) { TendBlob(look: $0.look, mood: .working, size: 34, phase: $0.look.hue, live: false) }
                                }
                                TypingBubble(look: first.look)
                            }
                            .transition(.messageArrival(mine: false))
                        }
                        Color.clear.frame(height: 1).id("end")
                            .onGeometryChange(for: EndMark.self) { EndMark(y: $0.frame(in: .named(RoomSpace.name)).minY, last: thread.last?.seq) } action: { mark in
                                endY = mark.y; endShown.last = mark.last; checkEnd()
                            }
                            .onDisappear { endY = .infinity; checkEnd() }
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 12)
                    .animation(.spring(response: 0.42, dampingFraction: 0.78), value: thread.count)
                    .animation(.spring(response: 0.42, dampingFraction: 0.78), value: working.map(\.id))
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
            .defaultScrollAnchor(.bottom)
            .scrollDismissesKeyboard(.interactively)
            .onChange(of: thread.count) { _, _ in
                guard nearEnd || thread.last?.author == .me else { return }
                withAnimation(.spring(response: 0.45, dampingFraction: 0.85)) { proxy.scrollTo("end", anchor: .bottom) }
            }
            .task(id: unreadFrom) { if let unreadFrom { proxy.scrollTo(unreadFrom, anchor: .top) } }
            .onChange(of: top.reveal) { _, _ in
                withAnimation(.spring(response: 0.5, dampingFraction: 0.86)) { proxy.scrollTo("top", anchor: .top) }
            }
        }
        .coordinateSpace(.named(RoomSpace.name))
        .roomTopEdge(inset: top.inset, wash: Theme.tint(look).opacity(0.10))
        // The room's colour: a wash from the top that fades into white.
        .background {
            LinearGradient(colors: [Theme.tint(look).opacity(0.10), Theme.tint(look).opacity(0.03), .clear], startPoint: .top, endPoint: .bottom)
                .ignoresSafeArea()
        }
        .environment(\.roomLook, look)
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
}


/// The top of a room with several helpers: one row each (what it is on,
/// tend's summary), the one you are talking to marked. Tap a row to talk
/// to that one; tap again for its whole summary.
struct CrewCard: View {
    let crew: Crew
    let target: String?
    @Environment(ChatStore.self) private var store
    @State private var open: String?

    var body: some View {
        #if os(macOS)
        let _ = ChatPerformanceBench.count("ThreadView123.body")
        #endif
        let tint = Theme.tint(crew.look)
        // The heading above already names the session, its computer and
        // how many windows: the card is only the helpers.
        VStack(alignment: .leading, spacing: 2) {
            ForEach(crew.members) { member in
                row(member)
            }
        }
        .padding(10)
        .background(tint.opacity(0.07), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(tint.opacity(0.2)))
    }

    private func row(_ member: Helper) -> some View {
        let tint = Theme.tint(member.look)
        let picked = member.id == target
        let expanded = open == member.id
        return Button {
            store.pick(member.id, in: crew.id)
            withAnimation(.spring(response: 0.4, dampingFraction: 0.84)) { open = expanded ? nil : member.id }
        } label: {
            HStack(alignment: .top, spacing: 8) {
                TendBlob(look: member.look, mood: member.state.mood, size: 26, phase: member.look.hue, live: false)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 5) {
                        Text("@\(member.handle)").font(.rounded(.caption, weight: .bold)).foregroundStyle(tint)
                        Text(member.state.label).font(.caption2.weight(.semibold))
                            .foregroundStyle(member.state == .needsYou ? Color.orange : Color.secondary)
                        Spacer(minLength: 4)
                        if picked {
                            Label("Talking to", systemImage: "arrowshape.turn.up.left.fill")
                                .font(.rounded(.caption2, weight: .bold))
                                .foregroundStyle(tint)
                        }
                    }
                    Text(member.title).font(.rounded(.subheadline, weight: .semibold)).foregroundStyle(.primary).lineLimit(expanded ? nil : 1)
                    Text(SummaryCard.summary(of: member)).font(.rounded(.footnote)).foregroundStyle(.secondary).lineLimit(expanded ? nil : 1)
                }
            }
            .multilineTextAlignment(.leading)
            .padding(8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(picked ? tint.opacity(0.11) : Color.clear, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .contentShape(RoundedRectangle(cornerRadius: 12))
        }
        .buttonStyle(.plain)
        .accessibilityHint("Talk to this helper")
        .accessibilityAddTraits(picked ? .isSelected : [])
    }
}

/// The top of a helper's room: what it is on, where, and tend's running
/// summary. Two lines folded; tap for all of it.
struct SummaryCard: View {
    let helper: Helper
    @State private var open = false

    var body: some View {
        #if os(macOS)
        let _ = ChatPerformanceBench.count("ThreadView186.body")
        #endif
        let tint = Theme.tint(helper.look)
        Button {
            withAnimation(.spring(response: 0.42, dampingFraction: 0.82)) { open.toggle() }
        } label: {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    Image(systemName: "text.alignleft").font(.system(size: 10, weight: .bold))
                    Text(helper.recap == nil ? "About this session" : "Summary")
                        .font(.rounded(.caption, weight: .bold))
                    Spacer(minLength: 4)
                    Text(facts).font(.caption2).foregroundStyle(.secondary).lineLimit(1)
                    Image(systemName: "chevron.down")
                        .font(.system(size: 10, weight: .bold))
                        .rotationEffect(.degrees(open ? 180 : 0))
                }
                .foregroundStyle(tint)
                Text(helper.title)
                    .font(.rounded(.subheadline, weight: .semibold))
                    .foregroundStyle(.primary)
                    .lineLimit(open ? nil : 1)
                Text(summary)
                    .font(.rounded(.footnote))
                    .foregroundStyle(.secondary)
                    .lineLimit(open ? nil : 2)
                if open {
                    VStack(alignment: .leading, spacing: 4) {
                        if let question = helper.question, helper.state == .needsYou {
                            line(symbol: "questionmark.bubble.fill", label: String(localized: "Asking"), text: question, color: .orange)
                        }
                        if let prompt = helper.lastPrompt {
                            line(symbol: "arrow.up.circle.fill", label: String(localized: "Last asked"), text: prompt, color: tint)
                        }
                        if let response = helper.lastResponse, helper.recap != nil {
                            line(symbol: "checkmark.circle.fill", label: String(localized: "Latest result"), text: response.firstLine ?? response, color: tint)
                        }
                    }
                    .transition(.opacity.combined(with: .move(edge: .top)))
                }
            }
            .multilineTextAlignment(.leading)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(12)
            .background(tint.opacity(0.07), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(tint.opacity(0.2)))
            .contentShape(RoundedRectangle(cornerRadius: 16))
        }
        .buttonStyle(.plain)
        .accessibilityHint(open ? "Folds the summary" : "Shows the whole summary")
    }

    /// "Claude · 12m" (the heading above says the computer and project).
    private var facts: String {
        var parts = [helper.maker]
        if let since = helper.since { parts.append(shortAge(since)) }
        return parts.joined(separator: " · ")
    }

    private var summary: String { Self.summary(of: helper) }

    /// tend's recap, or the best stand-in: what it was last asked.
    static func summary(of helper: Helper) -> String {
        if let recap = helper.recap, !recap.isEmpty { return recap }
        if let question = helper.question, helper.state == .needsYou { return question }
        if let response = helper.lastResponse { return response.firstLine ?? response }
        if let prompt = helper.lastPrompt { return String(localized: "Working on: \(prompt)") }
        return helper.state.label
    }

    private func line(symbol: String, label: String, text: String, color: Color) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Image(systemName: symbol).font(.caption2).foregroundStyle(color)
            Text(label).font(.rounded(.caption2, weight: .bold)).foregroundStyle(color)
            Text(text).font(.caption).foregroundStyle(.secondary).lineLimit(3)
        }
    }
}
