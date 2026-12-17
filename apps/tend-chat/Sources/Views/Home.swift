// The chat as two levels, like a messaging app: the list of rooms (Tend's
// room pinned first, then every tmux session) and one room. On the Mac and
// iPad the list stays beside the room; on a phone the app opens on the list
// and Back always returns to it, so a room is never more than one step
// away. The list carries what is new: each room's last line, how long ago,
// and how many messages you have not read.
// The rooms side by side in the detail: swipe to the next one in the
// list's order (RoomScreen). Big things (every computer, the full status,
// a screen) open in a side panel beside the chat.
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
    /// The list was folded away because the window got too narrow for it
    /// beside the room: it comes back when the window is wide again.
    @State private var listFolded = false
    @State private var windowWidth: CGFloat = 0
    /// iPad: the fold waiting for the split view to settle (see `settle`).
    @State private var settling: Task<Void, Never>?
    @State private var showPairing = false
    @State private var showSettings = false
    /// Tend's room picked for the person (a window turning regular): a
    /// search going on in the list stays.
    @State private var keepSearch = false
    /// `--render-ipad`: starts with the search field in use.
    private let startSearching: Bool
    #if os(macOS)
    /// This home's own window, to keep its width as the list comes back.
    @State private var widthHold = WindowWidthHold()
    #endif

    /// `selection`: the room to open with (nil on a phone: the list).
    init(selection: String? = nil, inspecting: Inspect? = nil, query: String = "", listHidden: Bool = false, searching: Bool = false) {
        _selection = State(initialValue: selection)
        _columns = State(initialValue: listHidden ? .detailOnly : .all)
        _inspecting = State(initialValue: inspecting)
        _query = State(initialValue: query)
        if selection != nil { _compactColumn = State(initialValue: .detail) }
        startSearching = searching
    }

    /// A search going on: the field in use, or words still in it (the
    /// field can lose focus as the window changes; the search has not ended).
    private var searchIntent: Bool { ListFold.searching(focused: searching, query: query) }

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
            // The room keeps a readable width, with the side panel beside
            // it when open: a narrower window stops there rather than
            // squeezing it (the list keeps its own).
            Group {
                if let current {
                    RoomScreen(
                        id: current,
                        back: compact ? { close() } : nil,
                        open: { open($0) },
                        settle: { selection = $0 },
                        listHidden: !compact && columns == .detailOnly,
                        showList: { choose(.all) },
                        inspecting: inspectingBinding,
                        showSettings: { showSettings = true },
                        showPairing: { showPairing = true },
                        find: find
                    )
                } else {
                    Placeholder()
                }
            }
            #if os(macOS)
            .navigationSplitViewColumnWidth(min: roomMin, ideal: inspecting == nil ? 680 : 1020)
            #endif
        }
        .navigationSplitViewStyle(.balanced)
        #if os(macOS)
        .background(WindowWidthHold.Reader(hold: widthHold))
        // `--render-resize` opens and closes the side panel this way.
        .onReceive(NotificationCenter.default.publisher(for: ResizeShots.togglePanel)) { _ in
            inspectingBinding.wrappedValue = inspecting == nil ? .computers : nil
        }
        #endif
        // On iPad too: a narrow Stage Manager window or Split View keeps
        // the room readable the same way.
        .onGeometryChange(for: CGFloat.self) { $0.size.width.rounded() } action: { width in
            // The first look counts as narrowing: a window restored too
            // narrow for the list folds it at once.
            let first = windowWidth == 0
            let narrowing = first || width < windowWidth
            windowWidth = width
            #if os(iOS)
            if first || settling != nil { settle(); return }
            #endif
            fold(narrowing: narrowing)
        }
        .onChange(of: columns, initial: true) { _, now in
            // Not a reason to drop a waiting fold: iPadOS sets the columns
            // back itself as it lays out (what the wait is for). The
            // person's own moves go through `choose`.
            if now != .detailOnly { listFolded = false }
            #if os(iOS)
            if IPadShots.asked { IPadShots.listShown = now != .detailOnly }
            #endif
        }
        .onChange(of: searching) { _, now in
            // A search the person starts keeps the list in view.
            if now { settling?.cancel(); settling = nil }
            #if os(iOS)
            if IPadShots.asked { IPadShots.searchFocused = now }
            #endif
        }
        #if os(iOS)
        .onChange(of: query, initial: true) { _, now in
            if IPadShots.asked { IPadShots.query = now }
        }
        #endif
        #if os(iOS)
        .sheet(isPresented: $showSettings) { SettingsView(standalone: true) }
        #endif
        .sheet(isPresented: $showPairing) { PairingView() }
        .tendFeedback(.impact(flexibility: .soft, intensity: 0.5), trigger: store.arrivalPulse)
        .tendFeedback(.selection, trigger: selection)
        .onAppear {
            // Beside the list there is always a room: Tend's to start with.
            if !compact, selection == nil {
                keepSearch = searchIntent
                selection = Self.tend
            }
            if startSearching {
                Task { @MainActor in
                    try? await Task.sleep(for: .milliseconds(500))
                    searching = true
                }
            }
        }
        .onChange(of: compact) { _, now in
            if !now, selection == nil {
                keepSearch = searchIntent
                selection = Self.tend
            }
            #if os(iOS)
            // From a phone-like width to a regular one: the split view is
            // laid out anew, so this is a first look again.
            if now { settling?.cancel(); settling = nil } else { settle() }
            #endif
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
            if ListFold.endsSearch(opening: now, picked: keepSearch) { query = ""; searching = false }
            keepSearch = false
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
        if compact { close() } else if columns == .detailOnly { choose(.all, animated: false) }
        searching = true
    }

    /// The person shows or hides the list: their choice stands, so a fold
    /// waiting for the split view to settle is dropped, and a list they
    /// hide is not brought back by the window widening.
    private func choose(_ now: NavigationSplitViewVisibility, animated: Bool = true) {
        settling?.cancel()
        settling = nil
        listFolded = false
        if animated { withAnimation { columns = now } } else { columns = now }
    }

    /// The least the room keeps: its own, and on a Mac the side panel's
    /// when open (on iPad the system lays the panel over a narrow room).
    private var roomMin: CGFloat {
        #if os(macOS)
        inspecting == nil ? 420 : 760
        #else
        380
        #endif
    }

    /// The list's own width as it is laid out (iPad's floating sidebar is
    /// wider than the Mac's least).
    private var listWidth: CGFloat {
        #if os(macOS)
        250
        #else
        320
        #endif
    }

    /// Folds the list away as the window narrows past what the list and
    /// the room need side by side (a little before, so the drag goes on
    /// instead of stopping at the window's least width), and unfolds it,
    /// if it was folded here, as the window widens again. Only a narrowing
    /// folds: a list the person shows in a narrow window stays.
    private func fold(narrowing: Bool) {
        // On a phone (or a compact iPad window) the list is a page of its own.
        guard !compact else { return }
        switch ListFold.decide(
            width: windowWidth, narrowing: narrowing, need: listWidth + roomMin,
            hidden: columns == .detailOnly, foldedHere: listFolded, searching: searchIntent
        ) {
        case .fold:
            unanimated { columns = .detailOnly }
            listFolded = true
        case .unfold:
            unanimated { columns = .all }
        case .stay:
            break
        }
    }

    #if os(iOS)
    /// iPadOS sets the columns back to its own choice as it first lays the
    /// split view out (measured: a fold on the first look was undone at
    /// once), so a fold then waits for it to settle. A newer measurement
    /// starts the wait again; the person moving the list or starting a
    /// search meanwhile cancels it, and a search still going on when it
    /// ends keeps the list (`ListFold`). Otherwise the width decides:
    /// fold when too narrow, unfold a list folded here when wide enough.
    private func settle() {
        settling?.cancel()
        settling = Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(300))
            guard !Task.isCancelled else { return }
            settling = nil
            fold(narrowing: windowWidth < listWidth + roomMin + 40)
        }
    }
    #endif

    /// Folding or unfolding the list as the window moves goes without
    /// animation: an animated fold left the window's least width where the
    /// fold began (measured: the drag stopped there).
    private func unanimated(_ change: () -> Void) {
        var transaction = Transaction()
        transaction.disablesAnimations = true
        withTransaction(transaction, change)
    }

    private func toggle(_ item: Inspect) {
        withAnimation(.spring(response: 0.4, dampingFraction: 0.86)) { inspect(inspecting == item ? nil : item) }
    }

    /// Every way the side panel opens or closes (menus, the room's toolbar)
    /// comes through here.
    private func inspect(_ item: Inspect?) {
        #if os(macOS)
        // A panel opening in a window too narrow for the list, the room and
        // the panel: the list makes way first, so the window keeps its size.
        if inspecting == nil, item != nil, columns != .detailOnly, windowWidth > 0, windowWidth < 250 + 760 + 40 {
            unanimated { columns = .detailOnly }
            listFolded = true
        }
        let closing = inspecting != nil && item == nil
        #endif
        inspecting = item
        #if os(macOS)
        // Closing it: a list that made way comes back if the window, at
        // the same width, now holds the list and the room (only one folded
        // here; one the person hid stays hidden). The split view would make
        // room for the list by widening the window (measured: 900 → 1200
        // pt), so this window keeps the width it had.
        if closing, ListFold.decide(
            width: windowWidth, narrowing: false, need: listWidth + roomMin,
            hidden: columns == .detailOnly, foldedHere: listFolded, searching: searchIntent
        ) == .unfold {
            widthHold.hold()
            fold(narrowing: false)
        }
        #endif
    }

    private var inspectingBinding: Binding<Inspect?> {
        Binding(get: { inspecting }, set: { inspect($0) })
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
                    choose(columns == .detailOnly ? .all : .detailOnly)
                }
            },
            lookAgain: currentTarget.map { helper in { toggle(.screen(helper.id)) } },
            computers: { toggle(.computers) }
        )
    }
}

/// What the list beside the room does as the window's width changes, apart
/// from the view so it can be checked (ChatLayoutTests). `need`: the list's
/// width and the room's least side by side.
enum ListFold: Equatable {
    case fold, unfold, stay

    /// A search is going on while its field is in use or words are left in it.
    static func searching(focused: Bool, query: String) -> Bool {
        focused || !query.isEmpty
    }

    /// Whether opening a room ends the search: a room the person opens
    /// does; Tend's room picked for them (a window turning regular, the
    /// first look) leaves a search going on as it was.
    static func endsSearch(opening room: String?, picked: Bool) -> Bool {
        room != nil && !picked
    }

    static func decide(width: CGFloat, narrowing: Bool, need: CGFloat, hidden: Bool, foldedHere: Bool, searching: Bool) -> ListFold {
        // Only a narrowing folds, a little before the room would squeeze,
        // and never the list being searched.
        if narrowing, !hidden, !searching, width > 0, width < need + 40 { return .fold }
        // Only a list folded here comes back, with room to spare.
        if !narrowing, foldedHere, hidden, width >= need + 120 { return .unfold }
        return .stay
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
        let name = store.endedName(id)
        let ended = String(localized: "\(ChatStore.host(ofRoom: id)) · Ended")
        let last = news?.last.map { $0.shown.plain.firstLine ?? $0.shown.plain }
        return Button { open(id) } label: {
            HStack(alignment: .center, spacing: 10) {
                Image(systemName: "moon.zzz.fill")
                    .font(.system(size: 14))
                    .foregroundStyle(.secondary)
                    .frame(width: 34, height: 34)
                    .background(Theme.hairline, in: Circle())
                    .frame(width: 36, height: 36)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text(name)
                            .font(.system(.subheadline, weight: unread > 0 ? .bold : .semibold))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                        // Which computer: sessions of one name on two
                        // computers are told apart here.
                        Text(ChatStore.host(ofRoom: id))
                            .font(.caption)
                            .foregroundStyle(.tertiary)
                            .lineLimit(1)
                        Spacer(minLength: 4)
                        if let at = news?.last?.at {
                            Text(shortAge(at)).font(.caption).foregroundStyle(.secondary)
                        }
                    }
                    HStack(alignment: .center, spacing: 6) {
                        Text(last ?? ended)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                        Spacer(minLength: 4)
                        if unread > 0 {
                            Text("\(unread)")
                                .font(.system(size: 11, weight: .semibold).monospacedDigit())
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 5)
                                .frame(minWidth: 18, minHeight: 16)
                                .background(Color.primary.opacity(0.09), in: Capsule())
                        }
                    }
                }
            }
            .padding(.vertical, 6)
            .padding(.horizontal, 10)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .background(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .fill(selected ? Color.primary.opacity(0.08) : Color.clear)
        )
        .padding(.horizontal, 8)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel([name, ended, last, unread > 0 ? String(localized: "\(unread) unread") : nil].compactMap { $0 }.joined(separator: ", "))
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
/// One row of the list, a button, marked when open; it follows its own
/// room, so news elsewhere does not redraw it.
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
        Button(action: open) {
            RoomRow(crew: crew, news: news, index: index, twice: twice)
                .padding(.horizontal, 10)
        }
        .buttonStyle(.plain)
        .background(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .fill(selected ? Color.primary.opacity(0.08) : Color.clear)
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
        let needsYou = (crew?.waiting ?? 0) > 0
        #if os(macOS)
        let _ = ChatPerformanceBench.count("RoomRow.body")
        #endif
        // Two lines, one colour: the name and when, then the last line and
        // a small badge. Orange only for a room that needs you.
        HStack(alignment: .center, spacing: 10) {
            Group {
                if let crew {
                    CrewFace(crew: crew, size: 34, showsCount: false)
                } else {
                    TendMark(size: 33).padding(0.5)
                }
            }
            .frame(width: 36, height: 36)
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(title)
                        .font(.system(.subheadline, weight: unread > 0 ? .bold : .semibold))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                    Spacer(minLength: 4)
                    if let at = news?.last?.at {
                        Text(shortAge(at))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
                HStack(alignment: .center, spacing: 6) {
                    Text(lastLine)
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    Spacer(minLength: 4)
                    badge(unread: unread, needsYou: needsYou)
                }
            }
        }
        .padding(.vertical, 6)
        .contentShape(Rectangle())
        .help(index < 9 ? "\(title) ⌘\(index + 1)" : title)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(accessibility)
    }

    /// Unread as one small count; a room that needs you shows it in
    /// orange (a dot when nothing is unread).
    @ViewBuilder
    private func badge(unread: Int, needsYou: Bool) -> some View {
        if unread > 0 {
            Text("\(unread)")
                .font(.system(size: 11, weight: .semibold).monospacedDigit())
                .foregroundStyle(needsYou ? Color.white : Color.secondary)
                .padding(.horizontal, 5)
                .frame(minWidth: 18, minHeight: 16)
                .background(needsYou ? Color.orange : Color.primary.opacity(0.09), in: Capsule())
        } else if needsYou {
            Circle().fill(Color.orange).frame(width: 8, height: 8)
        }
    }

    private var title: String {
        guard let crew else { return "Tend" }
        let name = crew.single.map { "@\($0.handle)" } ?? crew.name
        return twice && crew.single == nil ? "\(name) · \(crew.host)" : name
    }

    /// "mini · 3 windows · working", or Tend's own line (VoiceOver).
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

// MARK: Pieces

#if os(macOS)
/// Every computer, in the room's toolbar; how the fleet is doing on hover.
/// Its own view: that line reads every helper, and the room around it
/// should not redraw when any of them changes.
struct FleetButton: View {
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

/// Under the window's bar (the Mac's clear title bar, the floating buttons
/// on iPhone and iPad): the room fades out as it scrolls up, so messages
/// do not run hard into the buttons. A fixed gradient in the page's own
/// colour, drawn once: nothing in it follows the scroll.
struct TopFade: View {
    /// How much of the top the bar covers.
    let inset: CGFloat
    /// The room's wash over the page at the top, if it has one.
    var wash: Color? = nil

    var body: some View {
        let height = inset + 14
        ZStack {
            Theme.paper
            if let wash { wash }
        }
        .frame(height: height)
        .mask(LinearGradient(stops: [
            .init(color: .black, location: 0),
            .init(color: .black.opacity(0.9), location: inset * 0.55 / height),
            .init(color: .black.opacity(0.55), location: inset / height),
            .init(color: .clear, location: 1),
        ], startPoint: .top, endPoint: .bottom))
        .frame(maxHeight: .infinity, alignment: .top)
        .ignoresSafeArea(edges: .top)
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }
}

extension View {
    /// The room's top edge under the bar: the fade, over the scroll view.
    func roomTopEdge(inset: CGFloat, wash: Color? = nil) -> some View {
        overlay(alignment: .top) {
            if inset > 0 { TopFade(inset: inset, wash: wash) }
        }
    }

    /// For the room's scroll view: a soft edge, never the hard line.
    @ViewBuilder
    func softTopScrollEdge() -> some View {
        if #available(macOS 26.0, iOS 26.0, *) {
            scrollEdgeEffectStyle(.soft, for: .top)
        } else {
            self
        }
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

#if os(macOS)
/// Keeps one window's width for a moment while the list comes back beside
/// the room (the side panel closing): NavigationSplitView keeps the room's
/// width and widens the window by the list's. Only the home's own window,
/// only growth, and never while the person drags it.
@MainActor
final class WindowWidthHold {
    private weak var window: NSWindow?
    private var observer: NSObjectProtocol?
    private var release: Task<Void, Never>?

    /// From now until `seconds` pass (the panel's spring and the layout
    /// after it), the window's first growth goes back to the width it had,
    /// once. A drag or a shrink first ends the hold.
    func hold(for seconds: Double = 1) {
        guard let window else { return }
        let kept = window.frame
        stop()
        observer = NotificationCenter.default.addObserver(
            forName: NSWindow.didResizeNotification, object: window, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.restore(kept) }
        }
        // Holds self to the end, so the observer goes even if the home
        // went first; `stop` cancels it and lets go.
        release = Task { @MainActor in
            try? await Task.sleep(for: .seconds(seconds))
            guard !Task.isCancelled else { return }
            self.stop()
        }
    }

    private func restore(_ kept: CGRect) {
        guard let window, !window.inLiveResize, window.frame.width >= kept.width - 0.5 else {
            // Gone, being dragged, or narrower: the person's (or nothing to keep).
            stop()
            return
        }
        guard window.frame.width > kept.width + 0.5 else { return }
        // Once only: whatever widens it after this is not ours to undo.
        stop()
        // Never below what the window's content now needs.
        let content = window.frameRect(forContentRect: CGRect(origin: .zero, size: window.contentMinSize)).width
        var frame = window.frame
        frame.size.width = max(kept.width, window.minSize.width, content)
        frame.origin.x = kept.minX
        guard frame.width < window.frame.width else { return }
        window.setFrame(frame, display: true)
    }

    private func stop() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        release?.cancel()
        release = nil
    }

    /// Finds the window the home is in.
    struct Reader: NSViewRepresentable {
        let hold: WindowWidthHold
        func makeNSView(context: Context) -> NSView {
            let probe = Probe()
            probe.hold = hold
            return probe
        }
        func updateNSView(_ view: NSView, context: Context) {}

        final class Probe: NSView {
            weak var hold: WindowWidthHold?
            override func viewDidMoveToWindow() {
                super.viewDidMoveToWindow()
                hold?.window = window
            }
        }
    }
}
#endif
