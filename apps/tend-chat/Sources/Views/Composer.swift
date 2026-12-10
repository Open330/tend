// The one text field. In the main chat it shows who a message goes to
// (Tend, a replied-to helper, @mentions, @everyone) before it is sent;
// in a thread it always goes to that helper.
import SwiftUI

struct Composer: View {
    /// The helper whose thread this is; nil in the main chat.
    let thread: String?

    @Environment(ChatStore.self) private var store
    @State private var text = ""
    @FocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let problem = store.problem {
                Label(problem, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .lineLimit(2)
            }
            if thread == nil, text.isEmpty, store.replyTarget == nil, store.prefs.suggestions {
                suggestions.transition(.move(edge: .bottom).combined(with: .opacity))
            }
            if thread == nil { target }
            if thread == nil, let suggestions = mentionSuggestions, !suggestions.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(suggestions) { helper in
                            Button { complete(helper.handle) } label: {
                                HStack(spacing: 5) {
                                    TendBlob(look: helper.look, mood: helper.state.mood, size: 18, live: false)
                                    Text("@\(helper.handle)").font(.rounded(.caption, weight: .semibold))
                                }
                                .padding(.horizontal, 8).padding(.vertical, 4)
                                .background(Theme.wash(helper.look), in: Capsule())
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
            }
            HStack(alignment: .bottom, spacing: 8) {
                TextField(placeholder, text: $text, axis: .vertical)
                    .textFieldStyle(.plain)
                    .font(.rounded(.body))
                    .lineLimit(1...6)
                    .focused($focused)
                    .padding(.horizontal, 14).padding(.vertical, 10)
                    .background(Theme.bubble, in: RoundedRectangle(cornerRadius: 20))
                    .overlay(RoundedRectangle(cornerRadius: 20).stroke(Theme.hairline))
                    .onSubmit(send)
                Button(action: send) {
                    Image(systemName: canSend ? "arrow.up" : "sparkle")
                        .font(.system(size: 16, weight: .bold))
                        .contentTransition(.symbolEffect(.replace))
                        .foregroundStyle(.white)
                        .frame(width: 38, height: 38)
                        .background(canSend ? AnyShapeStyle(Theme.mine) : AnyShapeStyle(Color.secondary.opacity(0.28)), in: Circle())
                        .scaleEffect(canSend ? 1 : 0.88)
                        .animation(.spring(response: 0.3, dampingFraction: 0.55), value: canSend)
                }
                .buttonStyle(Squishy())
                .disabled(!canSend)
                .keyboardShortcut(.return, modifiers: .command)
                .accessibilityLabel("Send")
            }
        }
        .padding(.horizontal, 12)
        .padding(.top, 8)
        .padding(.bottom, 10)
        .background { Theme.chrome.background(.ultraThinMaterial).ignoresSafeArea(edges: .bottom) }
        .animation(.spring(response: 0.35, dampingFraction: 0.82), value: text.isEmpty)
        .animation(.spring(response: 0.35, dampingFraction: 0.82), value: store.replyTarget)
        .tendFeedback(.impact(weight: .light), trigger: store.sendPulse)
        .onChange(of: store.replyTarget) { _, target in if target != nil { focused = true } }
        .onChange(of: focused) { _, now in if thread == nil { store.composing = now } }
    }

    /// Things to try, when the field is empty: a status question, a bulk
    /// instruction, a reply to whoever needs you, a new task.
    private var suggestions: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(suggestionList, id: \.self) { suggestion in
                    Button {
                        if suggestion.hasSuffix(" ") { text = suggestion; focused = true } else { store.send(suggestion) }
                    } label: {
                        Text(suggestion.trimmingCharacters(in: .whitespaces))
                            .font(.rounded(.caption, weight: .semibold))
                            .foregroundStyle(Theme.accent)
                            .padding(.horizontal, 11).padding(.vertical, 6)
                            .background(Theme.bubble, in: Capsule())
                            .overlay(Capsule().stroke(Theme.accent.opacity(0.18)))
                    }
                    .buttonStyle(Squishy())
                }
            }
            .padding(.horizontal, 2)
        }
    }

    private var suggestionList: [String] {
        var list = [String(localized: "What's everyone doing?")]
        if let waiting = store.helpers.first(where: { $0.state == .needsYou }) {
            list.append("@\(waiting.handle) ")
        }
        list.append(String(localized: "@everyone pull main and rebase"))
        list.append(String(localized: "Fix the flaky login test"))
        return list
    }

    private var canSend: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    private var placeholder: String {
        if let thread, let helper = store.helper(thread) { return String(localized: "Tell @\(helper.handle)…") }
        if let target = store.replyTarget, let helper = store.helper(target) { return String(localized: "Reply to @\(helper.handle)…") }
        return String(localized: "Ask Tend, or @mention a helper…")
    }

    /// Who this message is going to, as it stands.
    @ViewBuilder
    private var target: some View {
        let addressee = store.addressee(of: text, replyingTo: store.replyTarget)
        HStack(spacing: 6) {
            switch addressee {
            case .tend:
                TendBlob(look: .tend, mood: .calm, size: 18, live: false)
                Text(text.isEmpty ? String(localized: "Tend hands new tasks to a computer") : String(localized: "New task for Tend"))
            case .everyone:
                Image(systemName: "person.3.fill").font(.caption)
                Text("Everyone who's free")
            case .helpers(let ids):
                let helpers = ids.compactMap { store.helper($0) }
                ForEach(helpers.prefix(4)) { TendBlob(look: $0.look, mood: $0.state.mood, size: 18, live: false) }
                Text(store.replyTarget != nil ? String(localized: "Replying to @\(helpers.first?.handle ?? "")") : String(localized: "To \(helpers.map { "@\($0.handle)" }.joined(separator: ", "))"))
                if let first = helpers.first, helpers.count == 1, first.state == .working {
                    Text("· gets it when free").foregroundStyle(.tertiary)
                }
            }
            Spacer()
            if store.replyTarget != nil {
                Button { store.replyTarget = nil } label: { Image(systemName: "xmark.circle.fill") }
                    .buttonStyle(.plain)
                    .foregroundStyle(.secondary)
                    .accessibilityLabel("Stop replying")
            }
        }
        .font(.caption.weight(.medium))
        .foregroundStyle(.secondary)
        .padding(.horizontal, 4)
    }

    /// Helpers matching the @word being typed.
    private var mentionSuggestions: [Helper]? {
        guard let last = text.split(separator: " ", omittingEmptySubsequences: false).last, last.hasPrefix("@") else { return nil }
        let partial = last.dropFirst().lowercased()
        return store.helpers.filter { partial.isEmpty || $0.handle.hasPrefix(partial) }
    }

    private func complete(_ handle: String) {
        var words = text.split(separator: " ", omittingEmptySubsequences: false).map(String.init)
        if !words.isEmpty { words.removeLast() }
        words.append("@\(handle) ")
        text = words.joined(separator: " ")
    }

    private func send() {
        guard canSend else { return }
        store.send(text, thread: thread)
        text = ""
    }
}
