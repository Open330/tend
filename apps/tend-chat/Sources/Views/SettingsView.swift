// Settings: where the chat connects, which computers and helpers it shows
// and how they look, how much news reaches the main chat, notifications,
// and how the app feels. A sheet on iPhone and iPad; the Settings window
// (⌘,) on the Mac.
import SwiftUI
#if os(macOS)
import AppKit
#endif

struct SettingsView: View {
    /// In a sheet with its own Done button (iOS).
    var standalone = false

    @Environment(ChatStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    @State private var showPairing = false
    @State private var confirmReset = false
    @State private var language = AppLanguage.current
    /// The language when Settings opened: a change needs a relaunch.
    @State private var startLanguage = AppLanguage.current

    var body: some View {
        NavigationStack {
            Form {
                connection
                helpers
                computers
                chat
                notifications
                feel
                about
            }
            .formStyle(.grouped)
            .navigationTitle("Settings")
            #if os(iOS)
            .navigationBarTitleDisplayMode(.inline)
            #endif
            .toolbar {
                if standalone {
                    ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
                }
            }
            .navigationDestination(for: SettingsPage.self) { page in
                switch page {
                case .helper(let id): HelperStyleEditor(helperID: id)
                case .guide: GuidePage()
                case .quickActions: QuickActionsPage()
                case .shortcuts: ShortcutsPage()
                }
            }
        }
        .sheet(isPresented: $showPairing) { PairingView() }
        #if os(macOS)
        .frame(minWidth: 460, idealWidth: 500, minHeight: 560, idealHeight: 640)
        #endif
    }

    // MARK: Sections

    private var connection: some View {
        Section {
            HStack(spacing: 14) {
                TendBlob(look: .tend, mood: store.isDemo ? .calm : .working, size: 52)
                VStack(alignment: .leading, spacing: 2) {
                    Text(connectionTitle).font(.rounded(.headline, weight: .bold))
                    Text(connectionDetail).font(.caption).foregroundStyle(.secondary)
                }
            }
            .padding(.vertical, 4)
            if store.isDemo {
                Button { showPairing = true } label: { Label("Connect to Your Dashboard…", systemImage: "link") }
                Button { store.startDemo(intro: true, fresh: true) } label: { Label("Restart the Demo", systemImage: "arrow.counterclockwise") }
            } else {
                Picker(selection: Bindable(store.prefs).pollSeconds) {
                    ForEach(Preferences.pollChoices, id: \.self) { Text(seconds($0)).tag($0) }
                } label: {
                    Label("Check for news every", systemImage: "arrow.triangle.2.circlepath")
                }
                Button(role: .destructive) { store.signOut() } label: { Label("Sign Out of This Dashboard", systemImage: "rectangle.portrait.and.arrow.right") }
            }
        } header: {
            Text("Connection")
        }
    }

    private var helpers: some View {
        Section {
            Picker(selection: Bindable(store.prefs).avatars) {
                ForEach(AvatarStyle.allCases, id: \.self) { Text($0.label).tag($0) }
            } label: {
                Label("Helpers look like", systemImage: "face.smiling")
            }
            .pickerStyle(.segmented)
            Picker(selection: Bindable(store.prefs).finish) {
                ForEach(BlobFinish.allCases, id: \.self) { Text($0.label).tag($0) }
            } label: {
                Label("Texture", systemImage: "drop")
            }
            .pickerStyle(.segmented)
            AvatarPreviewRow()
            if store.allHelpers.isEmpty {
                Text("No helpers right now.").foregroundStyle(.secondary)
            }
            ForEach(HelperOrder.sorted(store.allHelpers)) { helper in
                NavigationLink(value: SettingsPage.helper(helper.id)) {
                    HStack(spacing: 12) {
                        TendBlob(look: helper.look, mood: helper.state.mood, size: 34, phase: helper.look.hue, live: false)
                        VStack(alignment: .leading, spacing: 1) {
                            Text("@\(helper.handle)").font(.rounded(.body, weight: .semibold))
                            Text("\(helper.host) · \(helper.state.label)").font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        if store.prefs.style(helper.id).muted {
                            Image(systemName: "bell.slash.fill").font(.caption).foregroundStyle(.secondary)
                        }
                    }
                }
            }
        } header: {
            Text("Helpers")
        } footer: {
            Text("Give a helper a nickname, its own colour and shape, or keep its news in its thread.")
        }
    }

    private var computers: some View {
        Section {
            ForEach(store.allComputers) { computer in
                Toggle(isOn: Binding(
                    get: { !store.prefs.hiddenComputers.contains(computer.alias) },
                    set: { shown in
                        if shown { store.prefs.hiddenComputers.remove(computer.alias) } else { store.prefs.hiddenComputers.insert(computer.alias) }
                    }
                )) {
                    HStack(spacing: 10) {
                        Circle().fill(computer.online ? Color.green : Color.secondary.opacity(0.4)).frame(width: 8, height: 8)
                        VStack(alignment: .leading, spacing: 1) {
                            Text(computer.displayName)
                            Text(helperCount(on: computer.alias)).font(.caption).foregroundStyle(.secondary)
                        }
                    }
                }
            }
            Picker(selection: Bindable(store.prefs).defaultComputer) {
                Text("Ask me each time").tag(String?.none)
                ForEach(store.allComputers) { Text($0.displayName).tag(Optional($0.alias)) }
            } label: {
                Label("New tasks go to", systemImage: "arrow.turn.down.right")
            }
        } header: {
            Text("Computers")
        } footer: {
            Text("A hidden computer's helpers leave the chat; their work goes on.")
        }
    }

    private var chat: some View {
        Section("Chat") {
            Picker(selection: Bindable(store.prefs).news) {
                ForEach(NewsLevel.allCases, id: \.self) { Text($0.label).tag($0) }
            } label: {
                Label("News in the main chat", systemImage: "text.bubble")
            }
            Toggle(isOn: Bindable(store.prefs).suggestions) {
                Label("Suggestions over the keyboard", systemImage: "sparkles")
            }
            Toggle(isOn: Bindable(store.prefs).roomsAlwaysShown) {
                Label("Always show the row of rooms", systemImage: "rectangle.split.3x1")
            }
            NavigationLink(value: SettingsPage.quickActions) {
                LabeledContent {
                    Text("\(store.prefs.quickActions.count)")
                } label: {
                    Label("Quick Actions", systemImage: "plus.bubble")
                }
            }
            NavigationLink(value: SettingsPage.shortcuts) { Label("Keyboard Shortcuts", systemImage: "command") }
        }
    }

    private var notifications: some View {
        Section {
            Toggle(isOn: notifyBinding(\.notifyNeedsYou)) {
                Label("When a helper needs me", systemImage: "exclamationmark.bubble")
            }
            Toggle(isOn: notifyBinding(\.notifyFinished)) {
                Label("When a helper finishes", systemImage: "checkmark.bubble")
            }
        } header: {
            Text("Notifications")
        } footer: {
            Text("While Tend Chat is open in the background.")
        }
    }

    private var feel: some View {
        Section {
            Picker(selection: $language) {
                ForEach(AppLanguage.allCases, id: \.self) { Text($0.label).tag($0) }
            } label: {
                Label("Language", systemImage: "globe")
            }
            .onChange(of: language) { _, new in new.apply() }
            if language != startLanguage {
                #if os(macOS)
                Button { relaunch() } label: { Label("Reopen Tend Chat Now", systemImage: "arrow.clockwise") }
                #else
                Text("Close Tend Chat and open it again to switch.").font(.caption).foregroundStyle(.secondary)
                #endif
            }
            Picker(selection: Bindable(store.prefs).appearance) {
                ForEach(Appearance.allCases, id: \.self) { Text($0.label).tag($0) }
            } label: {
                Label("Appearance", systemImage: "circle.lefthalf.filled")
            }
            Picker(selection: Bindable(store.prefs).motion) {
                ForEach(MotionLevel.allCases, id: \.self) { Text($0.label).tag($0) }
            } label: {
                Label("Motion", systemImage: "wind")
            }
            #if os(iOS)
            Toggle(isOn: Bindable(store.prefs).haptics) {
                Label("Haptics", systemImage: "hand.tap")
            }
            #endif
        } header: {
            Text("Look and Feel")
        }
    }

    #if os(macOS)
    /// Starts a new copy of the app and quits this one, so a language
    /// change shows at once. The conversation is saved first.
    private func relaunch() {
        Task { @MainActor in
            await store.saveNow()
            let configuration = NSWorkspace.OpenConfiguration()
            configuration.createsNewApplicationInstance = true
            _ = try? await NSWorkspace.shared.openApplication(at: Bundle.main.bundleURL, configuration: configuration)
            NSApplication.shared.terminate(nil)
        }
    }
    #endif

    private var about: some View {
        Section {
            NavigationLink(value: SettingsPage.guide) { Label("How Tend Chat Works", systemImage: "questionmark.bubble") }
            LabeledContent("Version", value: version)
            Button("Reset All Settings", role: .destructive) { confirmReset = true }
                .confirmationDialog("Reset all settings?", isPresented: $confirmReset) {
                    Button("Reset", role: .destructive) { store.prefs.resetAll() }
                } message: {
                    Text("Nicknames, looks, hidden computers and every option go back to how they started.")
                }
        } header: {
            Text("About")
        }
    }

    // MARK: Helpers

    private var connectionTitle: String {
        if case .dashboard(let pairing) = store.source { return pairing.origin.host() ?? pairing.origin.absoluteString }
        return String(localized: "Demo fleet")
    }

    private var connectionDetail: String {
        let online = store.allComputers.filter(\.online).count
        let base = String(localized: "\(store.allHelpers.count) helpers · \(online) of \(store.allComputers.count) computers online")
        return store.isDemo ? String(localized: "Made-up helpers to try things on. ") + base : base
    }

    private func helperCount(on host: String) -> String {
        let count = store.allHelpers.filter { $0.host == host }.count
        return count == 1 ? String(localized: "1 helper") : String(localized: "\(count) helpers")
    }

    private func seconds(_ value: Double) -> String {
        String(localized: "\(Int(value)) seconds")
    }

    private var version: String {
        let info = Bundle.main.infoDictionary
        return "\(info?["CFBundleShortVersionString"] as? String ?? "?") (\(info?["CFBundleVersion"] as? String ?? "?"))"
    }

    /// Turning one on asks for permission first; if refused it stays off.
    private func notifyBinding(_ key: ReferenceWritableKeyPath<Preferences, Bool>) -> Binding<Bool> {
        Binding(
            get: { store.prefs[keyPath: key] },
            set: { on in
                guard on else { store.prefs[keyPath: key] = false; return }
                Task { @MainActor in store.prefs[keyPath: key] = await Notifier.requestPermission() }
            }
        )
    }
}

enum SettingsPage: Hashable {
    case helper(String)
    case guide
    case quickActions
    case shortcuts
}

/// Every shape in the chosen style, side by side, so the choice is visible.
private struct AvatarPreviewRow: View {
    @Environment(ChatStore.self) private var store

    var body: some View {
        let looks: [BlobLook] = store.prefs.avatars == .letters
            ? ["A", "M", "R", "S", "D", "C"].enumerated().map { BlobLook(hue: BlobLook.hues[($0.offset * 2) % BlobLook.hues.count], shape: .letter, letter: $0.element) }
            : BlobLook.helperShapes.enumerated().map { BlobLook(hue: BlobLook.hues[($0.offset * 2 + 1) % BlobLook.hues.count], shape: $0.element) }
        HStack(spacing: 4) {
            ForEach(Array(looks.enumerated()), id: \.offset) { index, look in
                TendBlob(look: look, mood: index == 1 ? .working : index == 3 ? .done : .calm, size: 42, phase: Double(index))
                    .frame(maxWidth: .infinity)
            }
        }
        .animation(.spring(response: 0.4, dampingFraction: 0.75), value: store.prefs.avatars)
    }
}

/// One helper's nickname, colour, shape and quiet switch.
struct HelperStyleEditor: View {
    let helperID: String
    @Environment(ChatStore.self) private var store
    @State private var nickname = ""
    @State private var nicknameProblem: String?
    @State private var pokes = 0

    var body: some View {
        Form {
            if let helper = store.helper(helperID) {
                Section {
                    VStack(spacing: 8) {
                        InteractiveBlob(look: helper.look, mood: helper.state.mood, size: 110, phase: helper.look.hue, draggable: true, hop: pokes)
                            .animation(.spring(response: 0.45, dampingFraction: 0.6), value: helper.look)
                        Text(helper.title).font(.rounded(.subheadline, weight: .semibold)).multilineTextAlignment(.center).lineLimit(2)
                        Text("\(helper.maker) on \(helper.host)").font(.caption).foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 8)
                }
                Section {
                    TextField("Nickname", text: $nickname, prompt: Text(FleetFeed.handle(from: helper.title, fallback: helper.kind)))
                        .autocorrectionDisabled()
                        #if os(iOS)
                        .textInputAutocapitalization(.never)
                        #endif
                        .onSubmit(saveNickname)
                    if let nicknameProblem {
                        Text(nicknameProblem).font(.caption).foregroundStyle(.orange)
                    }
                } header: {
                    Text("Nickname")
                } footer: {
                    Text("You @mention it by this name. Letters, digits and dashes.")
                }
                Section("Colour") {
                    LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 8), count: 6), spacing: 10) {
                        ForEach(BlobLook.hues, id: \.self) { hue in
                            Button {
                                restyle { $0.hue = hue }
                            } label: {
                                Circle()
                                    .fill(LinearGradient(colors: [Color(hue: hue, saturation: 0.34, brightness: 1), Color(hue: hue, saturation: 0.72, brightness: 0.88)], startPoint: .top, endPoint: .bottom))
                                    .frame(width: 30, height: 30)
                                    .overlay(Circle().stroke(Color.primary.opacity(abs(helper.look.hue - hue) < 0.001 ? 0.7 : 0), lineWidth: 2).padding(-4))
                            }
                            .buttonStyle(Squishy())
                        }
                    }
                    .padding(.vertical, 4)
                }
                Section("Shape") {
                    LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 6), count: 3), spacing: 10) {
                        ForEach(BlobShape.allCases, id: \.self) { shape in
                            Button {
                                restyle { $0.shape = shape }
                            } label: {
                                VStack(spacing: 4) {
                                    TendBlob(look: BlobLook(hue: helper.look.hue, shape: shape, letter: helper.look.letter), mood: .calm, size: 50, live: false)
                                    Text(shape.label).font(.rounded(.caption2, weight: .semibold)).foregroundStyle(helper.look.shape == shape ? Theme.accent : .secondary)
                                }
                                .padding(6)
                                .frame(maxWidth: .infinity)
                                .background(helper.look.shape == shape ? Theme.accent.opacity(0.12) : .clear, in: RoundedRectangle(cornerRadius: 12))
                            }
                            .buttonStyle(Squishy())
                        }
                    }
                }
                Section {
                    Toggle("Keep its news in its thread", isOn: Binding(
                        get: { store.prefs.style(helperID).muted },
                        set: { muted in store.prefs.setStyle(helperID) { $0.muted = muted } }
                    ))
                    Button("Reset This Helper") {
                        store.prefs.setStyle(helperID) { $0 = HelperStyle() }
                        nickname = ""
                        pokes += 1
                    }
                    .disabled(store.prefs.style(helperID).isEmpty)
                } footer: {
                    Text("Questions still reach you in its thread and in notifications.")
                }
            } else {
                Text("This helper has left.").foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
        .navigationTitle(store.helper(helperID).map { "@\($0.handle)" } ?? "")
        .onAppear { nickname = store.prefs.style(helperID).nickname ?? "" }
        .onDisappear(perform: saveNickname)
        .onChange(of: nickname) { _, _ in nicknameProblem = nil }
    }

    private func restyle(_ change: (inout HelperStyle) -> Void) {
        store.prefs.setStyle(helperID, change)
        pokes += 1
    }

    private func saveNickname() {
        let trimmed = nickname.trimmingCharacters(in: .whitespaces)
        if trimmed.isEmpty {
            store.prefs.setStyle(helperID) { $0.nickname = nil }
            return
        }
        guard let clean = Preferences.cleanHandle(trimmed) else {
            nicknameProblem = String(localized: "Pick a name with a letter or digit (not \"everyone\").")
            return
        }
        if store.allHelpers.contains(where: { $0.id != helperID && $0.handle == clean }) {
            nicknameProblem = String(localized: "Another helper is already @\(clean).")
            return
        }
        nickname = clean
        store.prefs.setStyle(helperID) { $0.nickname = clean }
    }
}

/// The editor as its own sheet (from a helper's context menu or thread).
struct HelperStyleSheet: View {
    let helperID: String
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            HelperStyleEditor(helperID: helperID)
                .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        #if os(macOS)
        .frame(minWidth: 420, minHeight: 600)
        #endif
    }
}

/// The mental model in five lines.
/// The messages the + menu offers: add, change, reorder, remove.
private struct QuickActionsPage: View {
    @Environment(ChatStore.self) private var store
    @State private var title = ""
    @State private var text = ""

    var body: some View {
        Form {
            Section {
                ForEach(Bindable(store.prefs).quickActions) { $action in
                    VStack(alignment: .leading, spacing: 4) {
                        TextField("Name", text: $action.title).font(.rounded(.body, weight: .semibold))
                        TextField("Message", text: $action.text, axis: .vertical).font(.callout).foregroundStyle(.secondary).lineLimit(1...4)
                    }
                    .padding(.vertical, 2)
                }
                .onDelete { store.prefs.quickActions.remove(atOffsets: $0) }
                .onMove { store.prefs.quickActions.move(fromOffsets: $0, toOffset: $1) }
            } footer: {
                Text("The + next to the message field puts one of these in the field; you can change it before sending.")
            }
            Section("New") {
                TextField("Name", text: $title)
                TextField("Message", text: $text, axis: .vertical).lineLimit(1...4)
                Button {
                    store.prefs.quickActions.append(QuickAction(title: title.trimmingCharacters(in: .whitespaces), text: text))
                    title = ""
                    text = ""
                } label: { Label("Add", systemImage: "plus") }
                .disabled(title.trimmingCharacters(in: .whitespaces).isEmpty || text.trimmingCharacters(in: .whitespaces).isEmpty)
            }
            Section {
                Button("Put Back the Starting Ones") { store.prefs.quickActions = QuickAction.defaults }
            }
        }
        .formStyle(.grouped)
        .navigationTitle("Quick Actions")
        #if os(iOS)
        .toolbar { EditButton() }
        #endif
    }
}

/// What the keyboard does, on the Mac and on iPad with a keyboard.
private struct ShortcutsPage: View {
    private let rows: [(String, String)] = [
        ("⌘[", String(localized: "Back to the room you jumped from")),
        ("⌘⌥← / ⌘⌥→", String(localized: "Previous or next room")),
        ("⌘1", String(localized: "Tend's room")),
        ("⌘2 … ⌘9", String(localized: "A helper's room, in order")),
        ("⌘K", String(localized: "Find a room")),
        ("⌘⇧R", String(localized: "Show or hide the row of rooms")),
        ("⌘R", String(localized: "Look at the helper's screen again")),
        ("⌘↩", String(localized: "Send")),
        ("⌘,", String(localized: "Settings")),
    ]

    var body: some View {
        Form {
            Section {
                ForEach(rows, id: \.0) { keys, what in
                    LabeledContent(what) {
                        Text(keys).font(.system(.body, design: .rounded, weight: .semibold)).foregroundStyle(.secondary)
                    }
                }
            } footer: {
                Text("On iPad, hold ⌘ to see them. Swiping between rooms is not remembered by Back; jumps (a face, a card, a notification, ⌘K) are.")
            }
        }
        .formStyle(.grouped)
        .navigationTitle("Keyboard Shortcuts")
    }
}

private struct GuidePage: View {
    var body: some View {
        Form {
            row(look: .tend, mood: .calm, title: "Tend", text: "The one you talk to. Ask for something and it finds a computer and a helper for it.")
            row(look: BlobLook(hue: BlobLook.hues[3], shape: .clover), mood: .working, title: "Helpers", text: "Each one is an agent working on one of your computers, with its own face and thread.")
            row(look: BlobLook(hue: BlobLook.hues[6], shape: .squircle), mood: .needsYou, title: "Reply or @mention", text: "What you write goes only to that helper. Its whole conversation is in its thread.")
            row(look: BlobLook(hue: BlobLook.hues[9], shape: .bloom), mood: .done, title: "@everyone", text: "Goes to every free helper at once; ones asking you something are left alone.")
            row(look: BlobLook(hue: BlobLook.hues[1], shape: .pebble), mood: .calm, title: "What's everyone doing?", text: "Tend answers from what it knows, with everyone's state in one card.")
        }
        .formStyle(.grouped)
        .navigationTitle("How It Works")
    }

    private func row(look: BlobLook, mood: BlobMood, title: LocalizedStringKey, text: LocalizedStringKey) -> some View {
        HStack(alignment: .top, spacing: 14) {
            TendBlob(look: look, mood: mood, size: 44, phase: look.hue)
            VStack(alignment: .leading, spacing: 3) {
                Text(title).font(.rounded(.headline, weight: .bold))
                Text(text).font(.callout).foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, 4)
    }
}
