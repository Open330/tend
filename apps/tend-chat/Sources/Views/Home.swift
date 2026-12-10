// The chat as two levels, like a messaging app: the list of rooms (Tend's
// room pinned first, then every tmux session) and one room. On the Mac and
// iPad the list stays beside the room; on a phone the app opens on the list
// and Back always returns to it, so a room is never more than one step
// away. The list carries what is new: each room's last line, how long ago,
// and how many messages you have not read.
// A room's header is the window's toolbar on the Mac (a floating glass bar on
// iPhone and iPad); its top card scrolls up under
// the bar and leaves a one-line version in it. Big things (every computer,
// the full status, a screen) open in a side panel beside the chat.
import SwiftUI

struct ChatHome: View {
    static let tend = "tend"

    @Environment(ChatStore.self) private var store
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var sizeClass
    #else
    @Environment(\.controlActiveState) private var windowState
    #endif
    /// The room on screen; nil on a phone while the list shows.
    @State private var selection: String?
    @State private var columns: NavigationSplitViewVisibility = .all
    @State private var compactColumn: NavigationSplitViewColumn = .sidebar
    @State private var query = ""
    /// Only this computer's rooms in the list.
    @State private var onComputer: String?
    @FocusState private var searching: Bool
    @State private var inspecting: Inspect?
    @State private var showPairing = false
    @State private var showSettings = false

    /// `selection`: the room to open with (nil on a phone: the list).
    init(selection: String? = nil, inspecting: Inspect? = nil, query: String = "", listHidden: Bool = false) {
        _selection = State(initialValue: selection)
        _columns = State(initialValue: listHidden ? .detailOnly : .all)
        _inspecting = State(initialValue: inspecting)
        _query = State(initialValue: query)
        if selection != nil { _compactColumn = State(initialValue: .detail) }
    }

    private var compact: Bool {
        #if os(iOS)
        sizeClass == .compact
        #else
        false
        #endif
    }

    /// Tend, then the rooms that need you, then the rest by latest news.
    private var order: [String] { store.listModel.order }

    private var current: String? {
        guard let selection else { return nil }
        return selection == Self.tend || store.crew(selection) != nil || store.endedRooms.contains(selection) ? selection : nil
    }

    var body: some View {
        #if os(macOS)
        let _ = ChatPerformanceBench.count("ChatHome.body")
        #endif
        NavigationSplitView(columnVisibility: $columns, preferredCompactColumn: $compactColumn) {
            RoomList(
                selection: $selection, query: $query, onComputer: $onComputer, searching: $searching,
                open: open, inspect: { toggle($0) },
                showSettings: { showSettings = true }, showPairing: { showPairing = true }
            )
            .navigationSplitViewColumnWidth(min: 250, ideal: 300, max: 400)
        } detail: {
            if let current {
                RoomScreen(
                    id: current,
                    back: compact ? { close() } : nil,
                    open: { open($0) },
                    listHidden: !compact && columns == .detailOnly,
                    showList: { withAnimation { columns = .all } },
                    inspecting: $inspecting,
                    showSettings: { showSettings = true },
                    showPairing: { showPairing = true },
                    find: find
                )
                .id(current)
            } else {
                Placeholder()
            }
        }
        .navigationSplitViewStyle(.balanced)
        #if os(iOS)
        .sheet(isPresented: $showSettings) { SettingsView(standalone: true) }
        #endif
        .sheet(isPresented: $showPairing) { PairingView() }
        .tendFeedback(.impact(flexibility: .soft, intensity: 0.5), trigger: store.arrivalPulse)
        .tendFeedback(.selection, trigger: selection)
        .onAppear {
            // Beside the list there is always a room: Tend's to start with.
            if !compact, selection == nil { selection = Self.tend }
        }
        .onChange(of: compact) { _, now in
            if !now, selection == nil { selection = Self.tend }
        }
        // A notification's room: links inside a window open there
        // directly; this is only for asks from outside (notifications).
        // The key window takes it; with none key, the first window to look.
        .onChange(of: store.openRequest, initial: true) { _, asked in
            guard asked != nil else { return }
            #if os(macOS)
            if windowState != .key {
                Task { @MainActor in
                    await Task.yield()
                    if let id = store.takeOpenRequest() { open(id) }
                }
                return
            }
            #endif
            if let id = store.takeOpenRequest() { open(id) }
        }
        .onChange(of: store.rooms) { _, rooms in
            // A session that ended stays open, to read; one that vanished
            // with nothing said goes.
            if let selection, selection != Self.tend, !rooms.contains(selection), !store.endedRooms.contains(selection) {
                if compact { close() } else { self.selection = Self.tend }
            }
        }
        // Settings that change who shows and how rooms are named.
        .onChange(of: ListSettings(store.prefs)) { _, _ in store.refreshList() }
        .onChange(of: compactColumn) { _, column in
            // Back by swiping on a phone: the room is closed, not hidden.
            if compact, column == .sidebar, selection != nil { selection = nil }
        }
        .onChange(of: selection) { _, now in
            if now != nil { query = ""; searching = false }
            // A helper's screen belongs to its room.
            if case .screen(let helperID) = inspecting, store.helper(helperID)?.roomID != now { inspecting = nil }
        }
        .focusedSceneValue(\.pager, actions)
    }

    // MARK: Moving

    /// A room, or a helper: its room, with it picked to talk to.
    private func room(for id: String) -> String? {
        if id == Self.tend || store.crew(id) != nil { return id }
        // A helper that left, or its session: the ended room, to read.
        let ended = store.endedRooms
        if ended.contains(id) { return id }
        if store.helper(id) == nil, let last = store.lastRoom(of: id), store.crew(last) != nil || ended.contains(last) { return last }
        guard let helper = store.helper(id), store.crew(helper.roomID) != nil else { return nil }
        // A draft being written there keeps its helper: going somewhere
        // (here or in another window) only picks when nothing is written.
        if store.drafts[helper.roomID]?.isEmpty != false { store.pick(helper.id, in: helper.roomID) }
        return helper.roomID
    }

    private func open(_ id: String) {
        guard let room = room(for: id) else { return }
        selection = room
        compactColumn = .detail
    }

    /// Back to the list (a phone).
    private func close() {
        selection = nil
        compactColumn = .sidebar
    }

    private func step(_ by: Int) {
        let order = order
        guard let current, let index = order.firstIndex(of: current) else {
            if let first = order.first { open(first) }
            return
        }
        open(order[max(0, min(order.count - 1, index + by))])
    }

    private func find() {
        if compact { close() } else if columns == .detailOnly { columns = .all }
        searching = true
    }

    private func toggle(_ item: Inspect) {
        withAnimation(.spring(response: 0.4, dampingFraction: 0.86)) { inspecting = inspecting == item ? nil : item }
    }

    private var currentTarget: Helper? {
        guard let current, let crew = store.crew(current) else { return nil }
        return store.target(in: crew)
    }

    private var actions: PagerActions {
        PagerActions(
            canBack: compact && selection != nil,
            back: close,
            previous: { step(-1) },
            next: { step(1) },
            room: { index in
                let order = order
                if index < order.count { open(order[index]) }
            },
            find: find,
            toggleRooms: {
                if compact { if selection == nil { open(Self.tend) } else { close() } } else {
                    withAnimation { columns = columns == .detailOnly ? .all : .detailOnly }
                }
            },
            lookAgain: currentTarget.map { helper in { toggle(.screen(helper.id)) } },
            computers: { toggle(.computers) }
        )
    }
}

/// What in Settings changes the list.
private struct ListSettings: Equatable {
    let hidden: Set<String>
    let styles: [String: HelperStyle]
    let avatars: AvatarStyle

    @MainActor
    init(_ prefs: Preferences) {
        hidden = prefs.hiddenComputers
        styles = prefs.styles
        avatars = prefs.avatars
    }
}

/// Beside the list when no room is picked (a wide window that just opened).
private struct Placeholder: View {
    var body: some View {
        VStack(spacing: 10) {
            TendMark(size: 54)
            Text("Pick a room to talk in.").font(.rounded(.subheadline)).foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.paper.ignoresSafeArea())
    }
}

// MARK: The list

/// Every room: search, a computer filter, Tend pinned on top, then the
/// rooms that need you and the rest by their latest news.
struct RoomList: View {
    @Environment(ChatStore.self) private var store
    @Binding var selection: String?
    @Binding var query: String
    @Binding var onComputer: String?
    var searching: FocusState<Bool>.Binding
    /// Goes to a room, or a helper's room with it picked.
    let open: (String) -> Void
    let inspect: (Inspect) -> Void
    let showSettings: () -> Void
    let showPairing: () -> Void

    /// The list's order, which ⌘1–9 and Previous/Next follow: Tend, the
    /// rooms that need you, then the others, the latest news first.
    @MainActor
    static func order(_ store: ChatStore) -> [String] { order(store: store, crews: store.crews) }

    @MainActor
    static func order(store: ChatStore, crews: [String: Crew]) -> [String] {
        let news = store.news
        let rooms = store.rooms.compactMap { crews[$0] }
        let latest: (Crew) -> Date = { news[$0.id]?.latest?.at ?? news[$0.id]?.last?.at ?? .distantPast }
        let waiting = rooms.filter { $0.waiting > 0 }.sorted { latest($0) > latest($1) }
        let others = rooms.filter { $0.waiting == 0 }.sorted { latest($0) > latest($1) }
        return [ChatHome.tend] + (waiting + others).map(\.id)
    }

    var body: some View {
        #if os(macOS)
        let began = ChatPerformanceBench.measuring ? ContinuousClock.now : nil
        #endif
        // Not the helpers themselves: the list follows its model, each
        // row its own room.
        let model = store.listModel
        let news = store.news
        let order = model.order
        #if os(macOS)
        let _ = ChatPerformanceBench.count("RoomList.body")
        let _ = began.map { ChatPerformanceBench.measure("RoomList.compute", since: $0) }
        #endif
        let rooms = order.dropFirst().filter { onComputer == nil || ChatStore.host(ofRoom: $0) == onComputer }
        // A plain scroll of rows, not a List: the system list reconfigures
        // every visible row whenever one changes (a poll every few seconds).
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 2) {
                if query.trimmingCharacters(in: .whitespaces).isEmpty {
                    row(nil, news: news[ChatHome.tend], index: 0, twice: false)
                    let waiting = rooms.filter { model.waiting.contains($0) }
                    if !waiting.isEmpty {
                        header(Text("Needs You").foregroundStyle(.orange))
                        ForEach(waiting, id: \.self) { id in
                            row(id, news: news[id], index: order.firstIndex(of: id) ?? .max, twice: model.namedTwice.contains(id))
                        }
                    }
                    header(Text("Sessions"))
                    ForEach(rooms.filter { !model.waiting.contains($0) }, id: \.self) { id in
                        row(id, news: news[id], index: order.firstIndex(of: id) ?? .max, twice: model.namedTwice.contains(id))
                    }
                    let ended = store.endedRooms.filter { onComputer == nil || ChatStore.host(ofRoom: $0) == onComputer }
                    if !ended.isEmpty {
                        header(Text("Ended"))
                        ForEach(ended, id: \.self) { id in endedRow(id, news: news[id]) }
                    }
                } else {
                    let found = matches(store.crews)
                    if found.isEmpty {
                        Text("No room or helper matches.").font(.callout).foregroundStyle(.secondary)
                            .padding(.horizontal, 18).padding(.vertical, 8)
                    }
                    ForEach(found) { match in
                        Button { open(match.id) } label: { matchRow(match).padding(.horizontal, 10).padding(.vertical, 4) }
                            .buttonStyle(.plain)
                            .padding(.horizontal, 8)
                    }
                }
            }
            .padding(.vertical, 6)
        }
        .background(Theme.paper)
        .safeAreaInset(edge: .top, spacing: 0) { filters }
        .navigationTitle("Tend Chat")
        #if os(iOS)
        .navigationBarTitleDisplayMode(.inline)
        #endif
        #if os(iOS)
        // On the Mac these are in the room's toolbar, beside the list.
        .toolbar {
            ToolbarItem(placement: .primaryAction) { menu }
        }
        #endif
    }

    /// A row that opens its room; the open one is marked in its colour
    /// (the system's selection would cover the row's own colours).
    private func header(_ title: Text) -> some View {
        title
            .font(.caption.weight(.semibold))
            .foregroundStyle(.secondary)
            .padding(.horizontal, 18)
            .padding(.top, 12)
            .padding(.bottom, 2)
            .accessibilityAddTraits(.isHeader)
    }

    private func row(_ room: String?, news: ChatStore.RoomNews?, index: Int, twice: Bool) -> some View {
        let id = room ?? ChatHome.tend
        return RoomListRow(room: room, news: news, index: index, twice: twice, selected: selection == id) { open(id) }
    }

    /// A session whose helpers have left: grey, to read what was said.
    private func endedRow(_ id: String, news: ChatStore.RoomNews?) -> some View {
        let selected = selection == id
        let unread = news?.unread ?? 0
        return Button { open(id) } label: {
            HStack(alignment: .top, spacing: 11) {
                Image(systemName: "moon.zzz.fill")
                    .font(.system(size: 17))
                    .foregroundStyle(.secondary)
                    .frame(width: 42, height: 42)
                    .background(Theme.hairline, in: Circle())
                VStack(alignment: .leading, spacing: 2) {
                    HStack(alignment: .firstTextBaseline) {
                        Text(store.endedName(id))
                            .font(.rounded(.subheadline, weight: unread > 0 ? .heavy : .semibold))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                        Spacer(minLength: 4)
                        if unread > 0 {
                            Text("\(unread)")
                                .font(.system(size: 11, weight: .heavy, design: .rounded))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 6)
                                .frame(minWidth: 20, minHeight: 20)
                                .background(Theme.accent, in: Capsule())
                        }
                    }
                    Text("\(ChatStore.host(ofRoom: id)) · Ended")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.secondary)
                    if let last = news?.last {
                        Text(last.text.plain)
                            .font(.caption)
                            .foregroundStyle(unread > 0 ? .primary : .secondary)
                            .lineLimit(2)
                    }
                }
            }
            .padding(.vertical, 4)
            .padding(.horizontal, 10)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .background(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .fill(selected ? Theme.hairline : Color.clear)
        )
        .padding(.horizontal, 8)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    // MARK: Search and computers

    private var filters: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass").font(.system(size: 12, weight: .bold)).foregroundStyle(.secondary)
                TextField("Find a room, helper or computer", text: $query)
                    .textFieldStyle(.plain)
                    .font(.rounded(.subheadline))
                    .focused(searching)
                    .onSubmit { if let first = matches(store.crews).first { open(first.id) } }
                    #if os(macOS)
                    .onExitCommand { query = ""; searching.wrappedValue = false }
                    #endif
                if !query.isEmpty {
                    Button { query = "" } label: { Image(systemName: "xmark.circle.fill") }
                        .buttonStyle(.plain)
                        .foregroundStyle(.secondary)
                        .accessibilityLabel("Clear")
                }
            }
            .padding(.horizontal, 10)
            .frame(height: 32)
            .background(Theme.hairline, in: Capsule())
            .help("Find (⌘K)")
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 5) {
                    chip(nil, label: String(localized: "All"), online: true, count: store.rooms.count)
                    ForEach(store.computers) { computer in
                        chip(computer.alias, label: computer.displayName, online: computer.online, count: store.rooms.filter { ChatStore.host(ofRoom: $0) == computer.alias }.count)
                    }
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.top, 6)
        .padding(.bottom, 8)
        #if os(macOS)
        .background(Theme.paper)
        #endif
    }

    private func chip(_ alias: String?, label: String, online: Bool, count: Int) -> some View {
        let selected = onComputer == alias
        return Button {
            withAnimation(.spring(response: 0.35, dampingFraction: 0.85)) { onComputer = alias }
        } label: {
            HStack(spacing: 4) {
                if alias != nil {
                    Circle().fill(online ? Color.green : Color.secondary.opacity(0.5)).frame(width: 6, height: 6)
                }
                Text(label).lineLimit(1)
                Text("\(count)").foregroundStyle(.secondary)
            }
            .font(.rounded(.caption, weight: selected ? .bold : .medium))
            .foregroundStyle(selected ? Color.primary : Color.secondary)
            .padding(.horizontal, 9)
            .frame(height: 24)
            .background(selected ? Theme.accent.opacity(0.14) : Theme.hairline, in: Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(alias == nil ? String(localized: "All computers") : label)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    /// Session names on more than one computer ("work-2" on two): their
    /// rows say which computer first.
    static func namesUsedTwice(_ crews: [String: Crew]) -> Set<String> {
        var seen: [String: Set<String>] = [:]
        for crew in crews.values { seen[crew.name, default: []].insert(crew.host) }
        return Set(seen.filter { $0.value.count > 1 }.keys)
    }

    private struct Match: Identifiable {
        /// A room's id, or a helper's (its room, with it picked).
        let id: String
        let helper: Helper?
        let crew: Crew?
    }

    /// Rooms by name or computer, then helpers by handle, title, project
    /// or what they are on.
    private func matches(_ crews: [String: Crew]) -> [Match] {
        let needle = query.trimmingCharacters(in: .whitespaces).lowercased()
        guard !needle.isEmpty else { return [] }
        var found: [Match] = []
        if "tend".contains(needle) { found.append(Match(id: ChatHome.tend, helper: nil, crew: nil)) }
        for id in store.rooms {
            guard let crew = crews[id] else { continue }
            if let computer = onComputer, crew.host != computer { continue }
            if crew.name.lowercased().contains(needle) || crew.host.lowercased().contains(needle) {
                found.append(Match(id: id, helper: nil, crew: crew))
            }
        }
        for id in store.rooms {
            guard let crew = crews[id] else { continue }
            if let computer = onComputer, crew.host != computer { continue }
            for helper in crew.members where found.allSatisfy({ $0.id != helper.id && !($0.crew?.single?.id == helper.id) }) {
                let fields = [helper.handle, helper.title, helper.project ?? "", helper.recap ?? "", helper.lastPrompt ?? ""]
                if fields.contains(where: { $0.lowercased().contains(needle) }) {
                    found.append(Match(id: helper.id, helper: helper, crew: crew))
                }
            }
        }
        return found
    }

    private func matchRow(_ match: Match) -> some View {
        HStack(spacing: 10) {
            if let helper = match.helper {
                TendBlob(look: helper.look, mood: helper.state.mood, size: 30, live: false)
            } else if let crew = match.crew {
                CrewFace(crew: crew, size: 30)
            } else {
                TendMark(size: 28)
            }
            VStack(alignment: .leading, spacing: 1) {
                Text(match.helper.map { "@\($0.handle)" } ?? match.crew.map { $0.single.map { "@\($0.handle)" } ?? $0.name } ?? "Tend")
                    .font(.rounded(.subheadline, weight: .semibold))
                    .foregroundStyle(match.helper.map { Theme.tint($0.look) } ?? match.crew.map { Theme.tint($0.look) } ?? .primary)
                Text(detail(match))
                    .font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
            Spacer(minLength: 4)
            if let state = match.helper?.state ?? match.crew?.state {
                Text(state.label).font(.rounded(.caption2, weight: .bold))
                    .foregroundStyle(state == .needsYou ? Color.orange : .secondary)
            }
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())
    }

    private func detail(_ match: Match) -> String {
        if let helper = match.helper {
            let room = match.crew.flatMap { $0.single == nil ? $0.name : nil }
            return [helper.title, room, helper.host].compactMap { $0 }.joined(separator: " · ")
        }
        if let crew = match.crew {
            return crew.single.map { "\($0.title) · \(crew.host)" } ?? "\(crew.host) · \(crew.members.map { "@\($0.handle)" }.joined(separator: " "))"
        }
        return String(localized: "Your helpers' news, new tasks")
    }

    // MARK: Menu

    private var menu: some View {
        Menu {
            Button { inspect(.computers) } label: { Label("Computers", systemImage: "desktopcomputer") }
            Button { inspect(.status) } label: { Label("What Everyone Is Doing", systemImage: "list.bullet.rectangle") }
            Divider()
            #if os(macOS)
            SettingsLink { Label("Settings…", systemImage: "gearshape") }
            #else
            Button(action: showSettings) { Label("Settings", systemImage: "gearshape") }
            #endif
            if store.isDemo {
                Button(action: showPairing) { Label("Connect to Your Dashboard…", systemImage: "link") }
            }
        } label: {
            Image(systemName: "ellipsis.circle")
        }
        .accessibilityLabel("More")
    }
}

/// One room in the list: its face, its name and computer, how it is doing,
/// the last thing said and what you have not read.
/// One row of the list, a button with its room's colour when open; it
/// follows its own room, so news elsewhere does not redraw it.
struct RoomListRow: View {
    @Environment(ChatStore.self) private var store
    /// Nil: Tend's room.
    let room: String?
    let news: ChatStore.RoomNews?
    let index: Int
    let twice: Bool
    let selected: Bool
    let open: () -> Void

    var body: some View {
        let crew = room.flatMap { store.crew($0) }
        let tint = crew.map { Theme.tint($0.look) } ?? Theme.accent
        Button(action: open) {
            RoomRow(crew: crew, news: news, index: index, twice: twice)
                .padding(.horizontal, 10)
                .padding(.vertical, 2)
        }
        .buttonStyle(.plain)
        .background(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .fill(selected ? tint.opacity(0.14) : Color.clear)
        )
        .padding(.horizontal, 8)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

struct RoomRow: View {
    @Environment(ChatStore.self) private var store
    /// Nil: Tend's room.
    let crew: Crew?
    let news: ChatStore.RoomNews?
    /// Its place in the list (⌘1–9).
    let index: Int
    /// Its name is used on another computer too.
    let twice: Bool

    var body: some View {
        let unread = news?.unread ?? 0
        #if os(macOS)
        let _ = ChatPerformanceBench.count("RoomRow.body")
        #endif
        HStack(alignment: .top, spacing: 11) {
            Group {
                if let crew {
                    CrewFace(crew: crew, size: 40)
                } else {
                    TendMark(size: 38).padding(1)
                }
            }
            .frame(width: 42, height: 42)
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(title)
                        .font(.rounded(.subheadline, weight: unread > 0 ? .heavy : .semibold))
                        .foregroundStyle(crew.map { Theme.tint($0.look) } ?? .primary)
                        .lineLimit(1)
                    Spacer(minLength: 4)
                    if let at = news?.last?.at {
                        Text(shortAge(at))
                            .font(.caption2.weight(unread > 0 ? .bold : .regular))
                            .foregroundStyle(unread > 0 ? Theme.accent : .secondary)
                    }
                }
                Text(facts)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(crew?.state == .needsYou ? Color.orange : .secondary)
                    .lineLimit(1)
                HStack(alignment: .top, spacing: 6) {
                    Text(lastLine)
                        .font(.caption)
                        .foregroundStyle(unread > 0 ? .primary : .secondary)
                        .lineLimit(2)
                    Spacer(minLength: 4)
                    if unread > 0 {
                        Text("\(unread)")
                            .font(.system(size: 11, weight: .heavy, design: .rounded))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 6)
                            .frame(minWidth: 20, minHeight: 20)
                            .background(Theme.accent, in: Capsule())
                    }
                }
            }
        }
        .padding(.vertical, 4)
        .contentShape(Rectangle())
        .help(index < 9 ? "\(title) ⌘\(index + 1)" : title)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(accessibility)
    }

    private var title: String {
        guard let crew else { return "Tend" }
        let name = crew.single.map { "@\($0.handle)" } ?? crew.name
        return twice && crew.single == nil ? "\(name) · \(crew.host)" : name
    }

    /// "mini · 3 windows · working", or Tend's own line.
    private var facts: String {
        guard let crew else { return FleetOverview.line(store) }
        // The computer is in the title already when the name is used twice.
        var parts = twice && crew.single == nil ? [] : [crew.host]
        if crew.single == nil { parts.append(String(localized: "\(crew.members.count) windows")) }
        parts.append(crew.waiting > 1 ? String(localized: "\(crew.waiting) need you") : crew.state.label)
        return parts.joined(separator: " · ")
    }

    private var lastLine: String {
        guard let last = news?.last else {
            return crew.map { $0.single.map(SummaryCard.summary(of:)) ?? $0.members.map { "@\($0.handle)" }.joined(separator: " ") } ?? ""
        }
        let text = last.shown.plain.firstLine ?? last.shown.plain
        switch last.author {
        case .me: return String(localized: "You: \(text)")
        case .helper(let id) where crew?.single == nil && crew != nil || crew == nil:
            return store.helper(id).map { "@\($0.handle): \(text)" } ?? text
        default: return text
        }
    }

    private var accessibility: String {
        var parts = [title, facts, lastLine]
        if let unread = news?.unread, unread > 0 { parts.append(String(localized: "\(unread) unread")) }
        return parts.joined(separator: ", ")
    }
}

// MARK: A room

/// A room's last message (ChatMessage.seq) and, while the end of the
/// conversation is on screen, the one reported read through. Not view
/// state: it changes while scrolling, and redrawing then would pull the
/// scroll back to the end.
final class EndInView {
    var last: Int?
    var reported: Int?
}

/// Where a room's end marker is, with the last message above it, from
/// one layout: a new message is never read by where the old end was.
struct EndMark: Equatable {
    var y: CGFloat
    var last: Int?
}

/// One room on screen: its header, the conversation, the composer, and the
/// side panel beside it.
struct RoomScreen: View {
    @Environment(ChatStore.self) private var store
    @Environment(\.scenePhase) private var phase
    let id: String
    /// Back to the list; only on a phone, where the list is not beside it.
    let back: (() -> Void)?
    /// Another room (or a helper in it), in this window.
    let open: (String) -> Void
    /// The list is folded away (or the window too narrow for it): the
    /// header then carries the rooms, to move between them.
    var listHidden = false
    var showList: () -> Void = {}
    @Binding var inspecting: Inspect?
    let showSettings: () -> Void
    let showPairing: () -> Void
    let find: () -> Void
    @State private var customizing: String?
    /// The top card has scrolled up under the header.
    @State private var tucked = false
    /// Bumped to scroll back to the top card.
    @State private var reveal = 0
    /// Where the header ends on screen, and how much room it takes.
    @State private var headerHeight: CGFloat = 80
    @State private var headerInset: CGFloat = 64
    /// The first message you had not read when the room opened: a line
    /// marks it.
    @State private var unreadFrom: String?
    @State private var opened = false
    /// Read only as far as reached the screen: reading older lines higher
    /// up leaves new ones unread.
    @State private var end = EndInView()

    private var crew: Crew? { id == ChatHome.tend ? nil : store.crew(id) }
    /// A session whose helpers have all left: read, not written in.
    private var ended: Bool { id != ChatHome.tend && crew == nil }
    /// Who a message typed here goes to.
    private var target: Helper? { crew.flatMap { store.target(in: $0) } }
    private var tint: Color? { crew.map { Theme.tint($0.look) } }

    var body: some View {
        #if os(macOS)
        let _ = ChatPerformanceBench.count("RoomScreen.body")
        #endif
        #if os(macOS)
        // On the Mac the side panel is a plain column of paper: the
        // system inspector draws it vibrant, which greys out its colours.
        HStack(spacing: 0) {
            room
            if let inspecting {
                Divider()
                panel(inspecting)
                    .frame(width: 340)
                    .transition(.move(edge: .trailing).combined(with: .opacity))
            }
        }
        #else
        room
            .inspector(isPresented: Binding(get: { inspecting != nil }, set: { if !$0 { inspecting = nil } })) {
                if let inspecting {
                    panel(inspecting)
                        .inspectorColumnWidth(min: 280, ideal: 360, max: 520)
                        .presentationDetents([.medium, .large])
                }
            }
        #endif
    }

    private func panel(_ item: Inspect) -> some View {
        InspectorPanel(item: item, go: { id in
            if back != nil { inspecting = nil }
            open(id)
        }, close: { withAnimation(.spring(response: 0.4, dampingFraction: 0.86)) { inspecting = nil } })
    }

    private var room: some View {
        Group {
            if id == ChatHome.tend {
                TendRoom(go: open, top: top, unreadFrom: unreadFrom, atEnd: endChanged)
            } else {
                CrewRoom(crewID: id, go: open, top: top, unreadFrom: unreadFrom, atEnd: endChanged)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.paper.ignoresSafeArea())
        #if os(macOS)
        // On the Mac the header is the window's own toolbar, as in Mail
        // or Messages: face and rooms on the left, the name and how it is
        // doing as the title, the room's buttons on the right.
        .navigationTitle(name)
        .navigationSubtitle(tucked ? compactSummary : subtitle)
        .toolbar { macToolbar }
        .onGeometryChange(for: CGFloat.self) { $0.frame(in: .global).minY } action: { top in
            headerHeight = top + 8
            headerInset = 0
        }
        #else
        .overlay(alignment: .top) { header }
        #endif
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if !ended {
                Composer(room: crew?.id, thread: target?.id)
                    .environment(\.roomLook, crew?.look)
            }
        }
        .environment(\.inspect) { item in
            withAnimation(.spring(response: 0.4, dampingFraction: 0.86)) { inspecting = item }
        }
        #if os(iOS)
        .toolbar(.hidden, for: .navigationBar)
        #endif
        .sheet(item: Binding(get: { customizing.map(SheetID.init) }, set: { customizing = $0?.id })) { HelperStyleSheet(helperID: $0.id) }
        .onAppear {
            guard !opened else { return }
            opened = true
            unreadFrom = store.news[id]?.firstUnread
        }
        // Back in the app: what came meanwhile gets its line, and is read
        // if the end shows, unless a notification takes you to another
        // room first (this one then goes away and the wait is cancelled).
        .task(id: phase) {
            guard phase == .active, opened, (store.news[id]?.unread ?? 0) > 0 else { return }
            try? await Task.sleep(for: .milliseconds(700))
            guard !Task.isCancelled, phase == .active else { return }
            unreadFrom = store.news[id]?.firstUnread ?? unreadFrom
            if let seq = end.reported { store.markRead(id, through: seq) }
        }
    }

    /// The end shows (through message `seq`) or not (nil).
    private func endChanged(_ seq: Int?) {
        end.reported = seq
        if let seq, phase == .active { store.markRead(id, through: seq) }
    }

    private var top: RoomTop {
        RoomTop(
            headerHeight: headerHeight,
            inset: headerInset,
            reveal: reveal,
            tucked: { now in
                if now != tucked { withAnimation(.spring(response: 0.35, dampingFraction: 0.9)) { tucked = now } }
            }
        )
    }

    // MARK: Header

    #if os(macOS)
    @ToolbarContentBuilder
    private var macToolbar: some ToolbarContent {
        ToolbarItemGroup(placement: .navigation) {
            if listHidden {
                RoomsMenu(current: id, open: open, showList: showList)
            }
            face.scaleEffect(0.8).frame(width: 30, height: 30)
                .help(name)
        }
        ToolbarItemGroup(placement: .primaryAction) {
            if let target {
                let open = inspecting == .screen(target.id)
                Button { toggle(.screen(target.id)) } label: {
                    Label("Its Screen", systemImage: open ? "rectangle.inset.filled.on.rectangle" : "rectangle.on.rectangle")
                }
                .help("Its screen (⌘R)")
                .accessibilityLabel(String(localized: "Screen of @\(target.handle)"))
            }
            FleetButton(open: inspecting == .computers) { toggle(.computers) }
            Button { toggle(.status) } label: {
                Label("What Everyone Is Doing", systemImage: inspecting == .status ? "list.bullet.rectangle.fill" : "list.bullet.rectangle")
            }
            .help("What Everyone Is Doing")
            menu
        }
    }
    #endif

    private var header: some View {
        HStack(spacing: 10) {
            if let back {
                Button(action: back) {
                    HStack(spacing: 4) {
                        Image(systemName: "chevron.backward").font(.system(size: 14, weight: .bold))
                        // Rooms (not messages) with something unread: a
                        // question counts once, and only rooms that can open.
                        let news = store.news
                        let others = ([ChatHome.tend] + store.rooms).filter { $0 != id && (news[$0]?.unread ?? 0) > 0 }.count
                        if others > 0 {
                            Text("\(others)").font(.rounded(.caption, weight: .bold))
                        }
                    }
                    .foregroundStyle(tint ?? .primary)
                    .frame(minWidth: 32, minHeight: 32)
                    .padding(.horizontal, 4)
                    .background(Theme.hairline, in: Capsule())
                    .contentShape(Capsule())
                }
                .buttonStyle(Squishy())
                .accessibilityLabel("Rooms")
            } else if listHidden {
                RoomsMenu(current: id, open: open, showList: showList)
                    .foregroundStyle(tint ?? .primary)
                    .frame(minWidth: 32, minHeight: 32)
            }
            face
            VStack(alignment: .leading, spacing: 1) {
                Text(name)
                    .font(.rounded(.headline, weight: .bold))
                    .foregroundStyle(tint ?? .primary)
                    .lineLimit(1)
                if tucked {
                    Button { reveal += 1 } label: {
                        HStack(spacing: 4) {
                            Image(systemName: crew == nil ? "square.grid.2x2" : "text.alignleft").font(.system(size: 9, weight: .bold))
                            Text(compactSummary).lineLimit(1)
                        }
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                    .transition(.opacity.combined(with: .move(edge: .bottom)))
                    .accessibilityHint("Shows the summary")
                } else if crew == nil {
                    // Tend's room: the computers, a tap from their panel.
                    Button { toggle(.computers) } label: {
                        HStack(spacing: 3) {
                            Text(subtitle)
                            Image(systemName: "chevron.right").font(.system(size: 8, weight: .bold))
                        }
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                    .transition(.opacity)
                    .accessibilityHint("Shows every computer")
                } else {
                    Text(subtitle)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .transition(.opacity)
                }
            }
            Spacer(minLength: 6)
            if let target {
                screenButton(target)
            }
            menu
        }
        .animation(.spring(response: 0.4, dampingFraction: 0.82), value: tucked)
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .glassCard(cornerRadius: 24, tint: tint)
        .padding(.horizontal, 10)
        .padding(.top, 4)
        .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
            headerHeight = frame.maxY
            headerInset = frame.height
        }
    }

    private func toggle(_ item: Inspect) {
        withAnimation(.spring(response: 0.4, dampingFraction: 0.86)) { inspecting = inspecting == item ? nil : item }
    }

    @ViewBuilder
    private var face: some View {
        if let crew {
            if let helper = crew.single {
                InteractiveBlob(
                    look: helper.look, mood: helper.state.mood, size: 36, phase: helper.look.hue,
                    gaze: store.composing ? CGSize(width: 0.2, height: 0.9) : .zero,
                    draggable: true, hop: store.sendPulse + (store.receivedPulse[helper.id] ?? 0)
                )
            } else {
                CrewFace(crew: crew, size: 36)
            }
        } else if ended {
            Image(systemName: "moon.zzz.fill")
                .font(.system(size: 15))
                .foregroundStyle(.secondary)
                .frame(width: 36, height: 36)
                .background(Theme.hairline, in: Circle())
        } else {
            TendMark(size: 34)
        }
    }

    /// The screen of the helper you talk to, beside the chat.
    private func screenButton(_ helper: Helper) -> some View {
        let open = inspecting == .screen(helper.id)
        return Button { toggle(.screen(helper.id)) } label: {
            Image(systemName: open ? "rectangle.inset.filled.on.rectangle" : "rectangle.on.rectangle")
                .font(.system(size: 13, weight: .bold))
                .foregroundStyle(tint ?? .primary)
                .frame(width: 32, height: 32)
                .background(open ? (tint ?? Theme.accent).opacity(0.16) : Theme.hairline, in: Circle())
                .contentShape(Circle())
        }
        .buttonStyle(Squishy())
        .help("Its screen (⌘R)")
        .accessibilityLabel(String(localized: "Screen of @\(helper.handle)"))
    }

    private var menu: some View {
        Menu {
            Section {
                Button(action: find) { Label("Find a Room…", systemImage: "magnifyingglass") }
                Button { toggle(.computers) } label: { Label("Computers", systemImage: "desktopcomputer") }
                Button { toggle(.status) } label: { Label("What Everyone Is Doing", systemImage: "list.bullet.rectangle") }
            }
            if let helper = target {
                Section("@\(helper.handle)") {
                    Button { toggle(.screen(helper.id)) } label: { Label("Look at Its Screen", systemImage: "rectangle.on.rectangle") }
                    Button { store.prefs.setStyle(helper.id) { $0.muted.toggle() } } label: {
                        store.prefs.style(helper.id).muted
                            ? Label("Show Its Questions in Tend's Room", systemImage: "bell")
                            : Label("Keep Its Questions in This Room", systemImage: "bell.slash")
                    }
                    Button { customizing = helper.id } label: { Label("Customize…", systemImage: "paintbrush") }
                }
            }
            Section {
                #if os(macOS)
                SettingsLink { Label("Settings…", systemImage: "gearshape") }
                #else
                Button(action: showSettings) { Label("Settings", systemImage: "gearshape") }
                #endif
                if store.isDemo {
                    Button(action: showPairing) { Label("Connect to Your Dashboard…", systemImage: "link") }
                }
            }
        } label: {
            #if os(macOS)
            Label("More", systemImage: "ellipsis.circle")
            #else
            Image(systemName: "ellipsis")
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(tint ?? .primary)
                .frame(width: 32, height: 32)
                .background(Theme.hairline, in: Circle())
                .contentShape(Circle())
            #endif
        }
        #if os(iOS)
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
        #endif
        .accessibilityLabel("More")
    }

    private var name: String {
        if ended { return store.endedName(id) }
        guard let crew else { return "Tend" }
        return crew.single.map { "@\($0.handle)" } ?? crew.name
    }

    private var subtitle: String {
        if ended { return String(localized: "\(ChatStore.host(ofRoom: id)) · Ended") }
        if let crew {
            if let helper = crew.single {
                return [helper.host, helper.project, helper.state.label].compactMap { $0 }.joined(separator: " · ")
            }
            return [crew.host, String(localized: "\(crew.members.count) windows"), crew.state.label].joined(separator: " · ")
        }
        let computers = store.computers.filter(\.online).count
        var parts: [String] = []
        if store.isDemo { parts.append(String(localized: "Demo")) }
        parts.append(String(localized: "\(computers) computers"))
        return parts.joined(separator: " · ")
    }

    /// The top card in one line, once it has scrolled away.
    private var compactSummary: String {
        if ended { return String(localized: "This session has ended.") }
        if let crew {
            if let helper = crew.single { return SummaryCard.summary(of: helper) }
            return crew.members.map { "@\($0.handle) \($0.state.label)" }.joined(separator: " · ")
        }
        return FleetOverview.line(store)
    }
}

// MARK: Pieces

#if os(macOS)
/// Every computer, in the room's toolbar; how the fleet is doing on hover.
/// Its own view: that line reads every helper, and the room around it
/// should not redraw when any of them changes.
private struct FleetButton: View {
    @Environment(ChatStore.self) private var store
    let open: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Label("Computers", systemImage: open ? "desktopcomputer.and.macbook" : "desktopcomputer")
        }
        .help(FleetOverview.line(store))
    }
}
#endif

/// Every room in a menu, for the header while the list is folded away:
/// Tend, the rooms that need you, then the rest by latest news, each with
/// what you have not read; the label counts the other rooms with news.
struct RoomsMenu: View {
    @Environment(ChatStore.self) private var store
    let current: String
    let open: (String) -> Void
    let showList: () -> Void
    /// More than this and the rest are in the list.
    static let most = 30

    var body: some View {
        let model = store.listModel
        let news = store.news
        let others = model.order.filter { $0 != current && (news[$0]?.unread ?? 0) > 0 }.count
        Menu {
            Button(action: showList) { Label("Show the List", systemImage: "sidebar.leading") }
            Section {
                ForEach(Array(model.order.prefix(Self.most)), id: \.self) { id in
                    let unread = news[id]?.unread ?? 0
                    Button { open(id) } label: {
                        let text = unread > 0 ? "\(title(id))  (\(unread))" : title(id)
                        if id == current {
                            Label(text, systemImage: "checkmark")
                        } else if model.waiting.contains(id) {
                            Label(text, systemImage: "exclamationmark.bubble")
                        } else {
                            Text(text)
                        }
                    }
                }
            }
            if model.order.count > Self.most {
                Button(action: showList) { Text("\(model.order.count - Self.most) More in the List…") }
            }
        } label: {
            Label {
                Text("Rooms")
            } icon: {
                Image(systemName: others > 0 ? "bubble.left.and.text.bubble.right.fill" : "bubble.left.and.bubble.right")
            }
            #if os(iOS)
            .labelStyle(.iconOnly)
            #endif
        }
        .help(others > 0 ? String(localized: "Rooms · \(others) with news") : String(localized: "Rooms"))
        .accessibilityLabel(others > 0 ? String(localized: "Rooms, \(others) with news") : String(localized: "Rooms"))
    }

    private func title(_ id: String) -> String {
        if id == ChatHome.tend { return "Tend" }
        guard let crew = store.crew(id) else { return store.endedName(id) }
        let name = crew.single.map { "@\($0.handle)" } ?? crew.name
        return store.listModel.namedTwice.contains(id) && crew.single == nil ? "\(name) · \(crew.host)" : name
    }
}

/// Under the composer: the room fades out instead of stopping at a bar.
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

/// What a room needs to fold its top card into the header.
struct RoomTop {
    var headerHeight: CGFloat
    /// Space to leave above the room's content for the floating header.
    var inset: CGFloat
    /// Bumped when the header asks to see the card again.
    var reveal: Int
    var tucked: (Bool) -> Void
}

extension View {
    /// Reports whether this (a room's top card) has gone up under the header.
    func tucks(_ top: RoomTop) -> some View {
        onGeometryChange(for: Bool.self) { proxy in
            proxy.frame(in: .global).midY < top.headerHeight
        } action: { top.tucked($0) }
    }

    /// Frosted glass over the room: a thin material, a bright edge that
    /// catches light at the top, and a soft shadow so it floats.
    /// (Liquid Glass, `glassEffect`, leaves off-screen renders blank, so
    /// it waits until it can be checked on a device.)
    func glassCard(cornerRadius: CGFloat, tint: Color? = nil) -> some View {
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        return background(.thinMaterial, in: shape)
            .background((tint ?? .clear).opacity(0.06), in: shape)
            .overlay(shape.strokeBorder(LinearGradient(colors: [.white.opacity(0.85), .white.opacity(0.2), .black.opacity(0.06)], startPoint: .top, endPoint: .bottom), lineWidth: 0.8))
            .shadow(color: .black.opacity(0.10), radius: 18, y: 6)
    }
}

// MARK: Keyboard

/// What the Go menu (and its shortcuts) can do in the focused window.
struct PagerActions {
    /// A room is open over the list (a phone): Back shows the list.
    var canBack: Bool
    var back: () -> Void
    var previous: () -> Void
    var next: () -> Void
    /// The room at this place in the list (0: Tend).
    var room: (Int) -> Void
    var find: () -> Void
    /// Shows or hides the list beside the room.
    var toggleRooms: () -> Void
    var lookAgain: (() -> Void)?
    var computers: () -> Void
}

private struct PagerKey: FocusedValueKey {
    typealias Value = PagerActions
}

extension FocusedValues {
    var pager: PagerActions? {
        get { self[PagerKey.self] }
        set { self[PagerKey.self] = newValue }
    }
}

/// The Go menu: on the Mac in the menu bar, on iPad in the ⌘ overlay.
struct RoomCommands: Commands {
    @FocusedValue(\.pager) private var pager

    var body: some Commands {
        CommandMenu("Go") {
            Button("Back to Rooms") { pager?.back() }
                .keyboardShortcut("[", modifiers: .command)
                .disabled(pager?.canBack != true)
            Button("Previous Room") { pager?.previous() }
                .keyboardShortcut(.upArrow, modifiers: [.command, .option])
                .disabled(pager == nil)
            Button("Next Room") { pager?.next() }
                .keyboardShortcut(.downArrow, modifiers: [.command, .option])
                .disabled(pager == nil)
            Divider()
            Button("Tend") { pager?.room(0) }
                .keyboardShortcut("1", modifiers: .command)
                .disabled(pager == nil)
            ForEach(1..<9, id: \.self) { index in
                Button(String(localized: "Room \(index + 1)")) { pager?.room(index) }
                    .keyboardShortcut(KeyEquivalent(Character("\(index + 1)")), modifiers: .command)
                    .disabled(pager == nil)
            }
            Divider()
            Button("Find a Room or Helper…") { pager?.find() }
                .keyboardShortcut("k", modifiers: .command)
                .disabled(pager == nil)
            Button("Show or Hide the List") { pager?.toggleRooms() }
                .keyboardShortcut("r", modifiers: [.command, .shift])
                .disabled(pager == nil)
            Button("Look at Its Screen") { pager?.lookAgain?() }
                .keyboardShortcut("r", modifiers: .command)
                .disabled(pager?.lookAgain == nil)
            Button("Computers") { pager?.computers() }
                .keyboardShortcut("e", modifiers: [.command, .shift])
                .disabled(pager == nil)
        }
    }
}
