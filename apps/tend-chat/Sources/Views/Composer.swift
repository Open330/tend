// The one text field. In the main chat it shows who a message goes to
// (Tend, a replied-to helper, @mentions, @everyone) before it is sent;
// in a room it goes to the helper picked there: in a room with several,
// the room's character comes apart to pick one.
import SwiftUI
import UniformTypeIdentifiers

struct Composer: View {
    /// The room this is in; nil in the main chat.
    var room: String? = nil
    /// The helper it goes to in that room; nil in the main chat.
    let thread: String?

    @Environment(ChatStore.self) private var store
    @Environment(\.roomLook) private var roomLook
    @FocusState private var focused: Bool
    @State private var importing = false
    @State private var fileProblem: String?
    @State private var picking = false

    /// Each room keeps its own unsent text and files.
    private var key: String { room ?? ChatPager.tend }
    private var crew: Crew? { room.flatMap { store.crew($0) } }
    /// Apart while you pick, and while the field waits for a first word.
    private var apart: Bool { picking || (focused && text.isEmpty) || targetLeft }
    /// The helper this draft was written for has left the room.
    private var targetLeft: Bool { crew.map { store.targetLeft(in: $0) } ?? false }

    /// A draft goes to whoever it was started for: starting one fixes the
    /// room's helper, so a change in the fleet (or in another window)
    /// does not send it to someone else.
    private func holdTarget() {
        guard let room, let thread, store.drafts[room]?.isEmpty != false else { return }
        store.drafts[room, default: Draft()].replyTo = thread
    }
    private var text: String {
        get { store.drafts[key]?.text ?? "" }
        nonmutating set {
            if !newValue.isEmpty { holdTarget() }
            store.drafts[key, default: Draft()].text = newValue
        }
    }
    private var textBinding: Binding<String> { Binding(get: { text }, set: { text = $0 }) }
    private var files: [AttachedFile] { store.drafts[key]?.files ?? [] }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let problem = store.problem {
                Label(problem, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .lineLimit(2)
            }
            // Only before the first message: after that they are in the way.
            if room == nil, text.isEmpty, store.replyTarget == nil, store.prefs.suggestions, !store.messages.contains(where: { $0.author == .me }) {
                suggestions.transition(.move(edge: .bottom).combined(with: .opacity))
            }
            if room == nil, !text.isEmpty || store.replyTarget != nil { target }
            if let crew, crew.members.count > 1 || targetLeft { picker(crew) }
            if let crew, targetLeft {
                Label("The helper you were writing to has left. Pick who it goes to.", systemImage: "person.crop.circle.badge.xmark")
                    .font(.caption)
                    .foregroundStyle(.orange)
                // Named buttons too: the faces alone are hard to reach
                // with VoiceOver and the keyboard.
                HStack(spacing: 6) {
                    ForEach(crew.members) { member in
                        Button { store.pick(member.id, in: crew.id); focused = true } label: {
                            Text("Send to @\(member.handle)").font(.rounded(.caption, weight: .semibold))
                        }
                        .buttonStyle(.bordered)
                        .tint(Theme.tint(member.look))
                    }
                }
            }
            if room == nil, let suggestions = mentionSuggestions, !suggestions.isEmpty {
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
            if !files.isEmpty || fileProblem != nil { fileChips }
            if replyGone {
                Label("The helper you were replying to has left. Clear the reply (×) to send this to Tend instead.", systemImage: "person.crop.circle.badge.xmark")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
            if tooLong {
                Label("Too long for one message (8 KB). Shorten it or remove a file.", systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
            HStack(alignment: .bottom, spacing: 8) {
                plusMenu
                field
                sendButton
            }
        }
        .padding(.horizontal, 12)
        .padding(.top, 8)
        .padding(.bottom, 10)
        .background { BottomFade() }
        .animation(.spring(response: 0.35, dampingFraction: 0.82), value: text.isEmpty)
        .animation(.spring(response: 0.35, dampingFraction: 0.82), value: store.replyTarget)
        .animation(.spring(response: 0.42, dampingFraction: 0.72), value: apart)
        .tendFeedback(.impact(weight: .light), trigger: store.sendPulse)
        .fileImporter(isPresented: $importing, allowedContentTypes: [.plainText, .sourceCode, .json, .commaSeparatedText, .yaml, .xml, .text], allowsMultipleSelection: true) { result in
            attach(result)
        }
        .onChange(of: store.replyTarget) { _, target in if target != nil { focused = true } }
        .onChange(of: focused) { _, now in if room == nil { store.composing = now } }
        .onChange(of: room) { _, _ in picking = false }
    }

    private var field: some View {
        TextField(placeholder, text: textBinding, axis: .vertical)
            .textFieldStyle(.plain)
            .font(.rounded(.body))
            .lineLimit(1...6)
            .focused($focused)
            .padding(.horizontal, 14).padding(.vertical, 10)
            .background(Theme.bubble, in: RoundedRectangle(cornerRadius: 20))
            .overlay(RoundedRectangle(cornerRadius: 20).stroke(Theme.hairline))
            .onSubmit(send)
    }

    private var sendStyle: AnyShapeStyle {
        guard canSend else { return AnyShapeStyle(Color.secondary.opacity(0.28)) }
        if let roomLook { return AnyShapeStyle(Theme.mine(roomLook)) }
        return AnyShapeStyle(Theme.mine)
    }

    private var sendButton: some View {
        Button(action: send) {
            Image(systemName: canSend ? "arrow.up" : "sparkle")
                .font(.system(size: 16, weight: .bold))
                .contentTransition(.symbolEffect(.replace))
                .foregroundStyle(.white)
                .frame(width: 38, height: 38)
                .background(sendStyle, in: Circle())
                .scaleEffect(canSend ? 1 : 0.88)
                .animation(.spring(response: 0.3, dampingFraction: 0.55), value: canSend)
        }
        .buttonStyle(Squishy())
        .disabled(!canSend)
        .keyboardShortcut(.return, modifiers: .command)
        .accessibilityLabel("Send")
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

    private var hasContent: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !files.isEmpty }
    /// The dashboard refuses anything over 8 KiB; say so before sending.
    private var tooLong: Bool { hasContent && !ChatStore.fits(text, files: files) }
    /// Replying to a helper that has left: hold the message until the
    /// reply is cleared, so it does not become a new task by surprise.
    private var replyGone: Bool { room == nil && store.replyTarget.map { store.helper($0) == nil } == true }
    private var canSend: Bool { hasContent && !tooLong && !replyGone && (room == nil || thread != nil) }

    private var placeholder: String {
        if let thread, let helper = store.helper(thread) { return String(localized: "Tell @\(helper.handle)…") }
        if room != nil { return String(localized: "Pick who this goes to…") }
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
                TendMark(size: 17)
                Text("New task for Tend")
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
        store.send(text, thread: thread, files: files)
        // In a room, the helper you picked stays picked.
        let picked = room != nil ? store.drafts[key]?.replyTo : nil
        store.drafts[key] = picked.map { Draft(replyTo: $0) }
        fileProblem = nil
    }

    /// Who in this room it goes to. Together, the room's character and the
    /// name; apart, every helper on its own: tap one.
    private func picker(_ crew: Crew) -> some View {
        let target = thread.flatMap { id in crew.members.first { $0.id == id } }
        return HStack(alignment: .center, spacing: 8) {
            CrewFace(crew: crew, size: 22, split: apart, selected: thread, pieceSize: 30) { id in
                if apart {
                    store.pick(id, in: crew.id)
                    picking = false
                    focused = true
                } else {
                    picking = true
                }
            }
            if !apart, let target {
                Button { picking = true } label: {
                    HStack(spacing: 4) {
                        Text("To @\(target.handle)").foregroundStyle(Theme.tint(target.look))
                        if target.state == .working { Text("· gets it when free").foregroundStyle(.tertiary) }
                        Image(systemName: "chevron.up.chevron.down").font(.system(size: 9, weight: .bold))
                    }
                }
                .buttonStyle(.plain)
                .transition(.opacity)
            }
            Spacer(minLength: 0)
        }
        .font(.caption.weight(.medium))
        .foregroundStyle(.secondary)
        .padding(.horizontal, 4)
        .accessibilityLabel(String(localized: "Pick who in \(crew.name) this goes to"))
    }

    // MARK: + menu

    /// Things to put in the message or do in this room: saved messages
    /// (Settings → Quick Actions), a text file, and per-room actions.
    private var plusMenu: some View {
        Menu {
            Section("Quick Actions") {
                ForEach(store.prefs.quickActions) { action in
                    Button(action.title) { insert(action.text) }
                }
            }
            Section {
                Button { importing = true } label: { Label("Attach a Text File…", systemImage: "doc.text") }
                if room == nil {
                    Button { insert("@everyone ") } label: { Label("Message Everyone Who's Free", systemImage: "person.3") }
                    Button { store.askStatus() } label: { Label("Ask What Everyone Is Doing", systemImage: "list.bullet.rectangle") }
                } else if let thread {
                    Button { Task { await store.look(at: thread) } } label: { Label("Look at Its Screen Again", systemImage: "arrow.clockwise") }
                }
            }
        } label: {
            Image(systemName: "plus")
                .font(.system(size: 16, weight: .bold))
                .foregroundStyle(roomLook.map(Theme.tint) ?? Theme.accent)
                .frame(width: 38, height: 38)
                .background(Theme.bubble, in: Circle())
                .contentShape(Circle())
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
        .accessibilityLabel("More")
    }

    private func insert(_ snippet: String) {
        let current = text
        text = current.isEmpty || current.hasSuffix(" ") || current.hasSuffix("\n") ? current + snippet : current + " " + snippet
        focused = true
    }

    private var fileChips: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(files) { file in
                    HStack(spacing: 5) {
                        Image(systemName: "doc.text").font(.caption)
                        Text(file.name).font(.rounded(.caption, weight: .semibold)).lineLimit(1)
                        Text(ByteCountFormatter.string(fromByteCount: Int64(file.text.utf8.count), countStyle: .file)).font(.caption2).foregroundStyle(.secondary)
                        Button {
                            store.drafts[key]?.files.removeAll { $0.id == file.id }
                        } label: { Image(systemName: "xmark.circle.fill") }
                            .buttonStyle(.plain)
                            .foregroundStyle(.secondary)
                            .accessibilityLabel("Remove \(file.name)")
                    }
                    .padding(.horizontal, 9).padding(.vertical, 5)
                    .background(Theme.bubble, in: Capsule())
                }
                if let fileProblem {
                    Label(fileProblem, systemImage: "exclamationmark.triangle.fill").font(.caption).foregroundStyle(.orange)
                }
            }
        }
    }

    /// Reads the picked files as text (helpers take text), up to a size
    /// that still reads well in a message.
    private func attach(_ result: Result<[URL], Error>) {
        guard case .success(let urls) = result else { return }
        fileProblem = nil
        for url in urls {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            guard let data = try? Data(contentsOf: url), let content = String(data: data, encoding: .utf8) else {
                fileProblem = String(localized: "\(url.lastPathComponent) is not text")
                continue
            }
            guard content.utf8.count <= AttachedFile.limit else {
                fileProblem = String(localized: "\(url.lastPathComponent) is too long to send as a message")
                continue
            }
            holdTarget()
            store.drafts[key, default: Draft()].files.append(AttachedFile(name: url.lastPathComponent, text: content))
        }
        focused = true
    }
}
