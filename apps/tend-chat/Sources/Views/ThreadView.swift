// A helper's room: everything between you and this one helper, in its
// colour, under a summary of what it is doing (tend's recap when it has
// one), and what its screens show now. Messages you sent it from Tend's
// room land here too.
import SwiftUI

struct HelperRoom: View {
    let helperID: String
    var go: (String) -> Void = { _ in }
    var top = RoomTop(headerHeight: 0, inset: 0, reveal: 0, tucked: { _ in })
    @State private var viewport: CGRect = .zero
    /// Where the end of the conversation is on screen (∞ when far away):
    /// new messages scroll into view only if you were already near it.
    @State private var endY: CGFloat = 0
    @Environment(ChatStore.self) private var store
    @State private var looking = false

    var body: some View {
        let helper = store.helper(helperID)
        let look = helper?.look ?? .seeded(helperID)
        let thread = store.thread(helperID)
        ScrollViewReader { proxy in
            ScrollView {
                VStack(spacing: 0) {
                    Group {
                        if let helper {
                            SummaryCard(helper: helper)
                        } else {
                            Text("This helper has left.").font(.callout).foregroundStyle(.secondary).frame(maxWidth: .infinity).padding()
                        }
                    }
                    .tucks(top)
                    .id("top")
                    .padding(.horizontal, 16)
                    .padding(.top, 8)
                    LazyVStack(alignment: .leading, spacing: 16) {
                        ForEach(thread) { message in
                            MessageRow(message: message, inThread: true, onOpen: go)
                                .id(message.id)
                                .transition(.messageArrival(mine: message.author == .me))
                        }
                        if let helper, helper.state == .working {
                            HStack(alignment: .bottom, spacing: 10) {
                                TendBlob(look: helper.look, mood: .working, size: 34, phase: helper.look.hue)
                                TypingBubble(look: helper.look)
                            }
                            .transition(.messageArrival(mine: false))
                        }
                        // What it shows now, last: the newest thing in the room.
                        screens(look).id("end")
                        Color.clear.frame(height: 1)
                            .onGeometryChange(for: CGFloat.self) { $0.frame(in: .global).minY } action: { endY = $0 }
                            .onDisappear { endY = .infinity }
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 12)
                    .animation(.spring(response: 0.42, dampingFraction: 0.78), value: thread.count)
                    .animation(.spring(response: 0.42, dampingFraction: 0.78), value: helper?.state)
                }
                // Short conversations start at the top, not the bottom.
                .frame(minHeight: max(0, viewport.height - top.inset - 1), alignment: .top)
            }
            .contentMargins(.top, top.inset, for: .scrollContent)
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { viewport = $0 }
            .defaultScrollAnchor(.bottom)
            .scrollDismissesKeyboard(.interactively)
            .onChange(of: thread.count) { _, _ in
                guard nearEnd || thread.last?.author == .me else { return }
                withAnimation(.spring(response: 0.45, dampingFraction: 0.85)) { proxy.scrollTo("end", anchor: .bottom) }
            }
            .onChange(of: top.reveal) { _, _ in
                withAnimation(.spring(response: 0.5, dampingFraction: 0.86)) { proxy.scrollTo("top", anchor: .top) }
            }
        }
        // The room's colour: a wash from the top that fades into white.
        .background {
            LinearGradient(colors: [Theme.tint(look).opacity(0.10), Theme.tint(look).opacity(0.03), .clear], startPoint: .top, endPoint: .bottom)
                .ignoresSafeArea()
        }
        .environment(\.roomLook, look)
        .task(id: helperID) { await refresh() }
    }

    private var nearEnd: Bool { endY - viewport.maxY < 160 }

    private func screens(_ look: BlobLook) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("Screens").font(.rounded(.caption, weight: .bold)).foregroundStyle(.secondary)
                Spacer()
                Button {
                    Task { await refresh() }
                } label: {
                    if looking { ProgressView().controlSize(.small) } else { Label("Look again", systemImage: "arrow.clockwise") }
                }
                .font(.caption)
                .buttonStyle(.plain)
                .foregroundStyle(Theme.tint(look))
                .disabled(looking)
            }
            ForEach(store.screens[helperID] ?? []) {
                AttachmentView(attachment: $0).transition(.scale(scale: 0.92).combined(with: .opacity))
            }
        }
    }

    private func refresh() async {
        looking = true
        await store.look(at: helperID)
        withAnimation(.spring(response: 0.4, dampingFraction: 0.8)) { looking = false }
    }
}

/// The top of a helper's room: what it is on, where, and tend's running
/// summary. Two lines folded; tap for all of it.
struct SummaryCard: View {
    let helper: Helper
    @State private var open = false

    var body: some View {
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

    /// "Claude · mini · billing-api · 12m"
    private var facts: String {
        var parts = [helper.maker, helper.host]
        if let project = helper.project { parts.append(project) }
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
