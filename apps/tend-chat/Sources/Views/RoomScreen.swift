// The rooms side by side: swipe to the next room in the list's order, or
// pick one in the list and the pager goes there. Each page is a room with
// its own heading (face, name, how it is doing) and its top card (Tend's
// overview, a helper's summary) at the top of the conversation; the bar
// above is left clear, a few buttons and nothing else, as in the window's
// own title bar. One composer under the pages writes to the room in front.
import SwiftUI

struct RoomScreen: View {
    @Environment(ChatStore.self) private var store
    /// The room in front.
    let id: String
    /// Back to the list; only on a phone, where the list is not beside it.
    let back: (() -> Void)?
    /// Another room (or a helper in it), in this window.
    let open: (String) -> Void
    /// Swiped to this room: it becomes the one in front.
    var settle: (String) -> Void = { _ in }
    /// The list is folded away (or the window too narrow for it): the
    /// bar then carries the rooms, to move between them.
    var listHidden = false
    var showList: () -> Void = {}
    @Binding var inspecting: Inspect?
    let showSettings: () -> Void
    let showPairing: () -> Void
    let find: () -> Void
    @State private var customizing: String?
    /// Where the pager is; follows `id` and leads it while swiping.
    @State private var page: String?
    /// The rooms in the list's order when it was last laid out. Kept while
    /// you swipe, so news elsewhere does not move the room next to you;
    /// taken again when you pick a room or one comes or goes.
    @State private var order: [String] = []
    /// On the pager: the room in front and the one on each side, never
    /// more, so its offsets are exact and its cost does not grow with the
    /// number of rooms. After a swipe it is laid out around the new room.
    @State private var pages: [String] = []
    /// The room a swipe came to rest on (not a pick from the list).
    @State private var swipedTo: String?
    /// iPhone and iPad: a swipe is under way on the pager.
    @State private var swiping = false
    /// Rooms came or went during a swipe: the pages are laid out again
    /// once it ends, never under a finger.
    @State private var roomsMoved = false
    /// iPhone and iPad: how much the floating buttons cover.
    @State private var barInset: CGFloat = 0
    /// The width of one page (the room's visible width); 0 until known.
    @State private var width: CGFloat = 0
    /// What the list beside the room and the bar above it cover.
    @State private var covered = EdgeInsets()

    private var crew: Crew? { id == ChatHome.tend ? nil : store.crew(id) }
    /// A session whose helpers have all left: read, not written in.
    private var ended: Bool { id != ChatHome.tend && crew == nil }
    /// Who a message typed here goes to.
    private var target: Helper? { crew.flatMap { store.target(in: $0) } }
    private var tint: Color? { crew.map { Theme.tint($0.look) } }

    var body: some View {
        #if os(macOS)
        let _ = ChatPerformanceBench.count("RoomScreen.body")
        // On the Mac the side panel is a plain column of paper: the
        // system inspector draws it vibrant, which greys out its colours.
        // Beside the room while both fit; over the room's trailing edge
        // when the window is too narrow for the room to stay readable.
        GeometryReader { proxy in
            let beside = proxy.size.width >= Self.roomMin + Self.panelWidth
            ZStack(alignment: .trailing) {
                HStack(spacing: 0) {
                    room
                    if let inspecting, beside {
                        Divider()
                        panel(inspecting)
                            .frame(width: Self.panelWidth)
                            .transition(.move(edge: .trailing).combined(with: .opacity))
                    }
                }
                if let inspecting, !beside {
                    HStack(spacing: 0) {
                        Divider()
                        panel(inspecting)
                    }
                    .frame(width: min(Self.panelWidth, proxy.size.width))
                    .background(Theme.paper)
                    .shadow(color: .black.opacity(0.14), radius: 14, x: -3)
                    .transition(.move(edge: .trailing).combined(with: .opacity))
                }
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

    #if os(macOS)
    /// The side panel's width, and the least the room keeps beside it.
    private static let panelWidth: CGFloat = 340
    private static let roomMin: CGFloat = 380
    #endif

    private func panel(_ item: Inspect) -> some View {
        InspectorPanel(item: item, go: { id in
            if back != nil { inspecting = nil }
            open(id)
        }, close: { withAnimation(.spring(response: 0.4, dampingFraction: 0.86)) { inspecting = nil } })
    }

    // MARK: Pages

    private func freshOrder(_ room: String) -> [String] {
        var order = store.listModel.order
        // An ended room, read from the list's Ended section, is a page too.
        if !order.contains(room) { order.append(room) }
        return order
    }

    private func window(_ room: String) -> [String] { Self.neighbours(of: room, in: order) }

    /// The room and the one on each side of it in `order` (one side at the
    /// ends; the room alone when it is not in the order).
    nonisolated static func neighbours(of room: String, in order: [String]) -> [String] {
        guard let index = order.firstIndex(of: room) else { return [room] }
        return Array(order[max(0, index - 1)...min(order.count - 1, index + 1)])
    }

    private var room: some View {
        ScrollViewReader { proxy in
            Color.clear
                .overlay {
                    // Laid out once the width is known: pages placed at a
                    // passing width would land between rooms.
                    if width > 0 { pagerLifecycle(pager(proxy)) }
                }
                // What the list beside it and the bar above cover. The
                // pager takes that space itself (a scroll view would turn it
                // into an inset and stop between rooms): the list's part is
                // left empty, the bar's part is scrolled under.
                .onGeometryChange(for: EdgeInsets.self) { $0.safeAreaInsets } action: { covered = $0 }
                .onGeometryChange(for: CGFloat.self) { $0.size.width.rounded() } action: { width = $0 }
        }
        .background(Theme.paper.ignoresSafeArea())
        #if os(macOS)
        .navigationTitle(name)
        .toolbar { macToolbar }
        .clearTitleBar()
        #else
        .overlay(alignment: .top) { bar }
        .toolbar(.hidden, for: .navigationBar)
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
        .sheet(item: Binding(get: { customizing.map(SheetID.init) }, set: { customizing = $0?.id })) { HelperStyleSheet(helperID: $0.id) }
    }

    /// Above a room's conversation: the window's bar on the Mac, the
    /// floating buttons on iPhone and iPad.
    private var topInset: CGFloat {
        #if os(macOS)
        covered.top
        #else
        barInset
        #endif
    }

    private func page(_ room: String) -> some View {
        // Compared by what it shows: a swipe moving the pages (or the bar
        // around them changing) does not redraw the rooms.
        RoomPage(id: room, current: room == id, inset: topInset, open: open).equatable()
    }

    private func swiped(_ room: String) {
        // Only to a room that is still there (one can go mid-swipe).
        let there = room == ChatHome.tend || store.crew(room) != nil || store.endedRooms.contains(room)
        guard room != id, there else { return }
        swipedTo = room
        settle(room)
    }

    @ViewBuilder
    private func pager(_ proxy: ScrollViewProxy) -> some View {
        #if os(macOS)
        SlidePager(pages: pages, current: id, width: width, page: page, swiped: swiped)
        #else
        ScrollView(.horizontal) {
            LazyHStack(spacing: 0) {
                ForEach(pages, id: \.self) { room in
                    page(room)
                        .frame(width: width)
                        .id(room)
                }
            }
            .scrollTargetLayout()
        }
        .scrollTargetBehavior(.paging)
        .scrollPosition(id: $page, anchor: .leading)
        .scrollIndicators(.hidden)
        .scrollDisabled(pages.count < 2)
        .modifier(SwipeEnds(page: page, swiping: $swiping) { if let room = $0 { swiped(room) } })
        // A paging scroll view keeps its offset, not its page, when its
        // size changes: once the pages are laid out at the new size, the
        // room in front back at its edge. Held while a swipe is under way
        // (a room coming or going then waits for it to end).
        .task(id: Layout(width: width, leading: covered.leading, pages: pages, swiping: swiping)) {
            await Task.yield()
            await Task.yield()
            guard !Task.isCancelled, !swiping else { return }
            page = id
            proxy.scrollTo(id, anchor: .leading)
        }
        #endif
    }

    private func pagerLifecycle(_ pager: some View) -> some View {
        pager
        .padding(.leading, covered.leading)
        #if os(macOS)
        .ignoresSafeArea(.container, edges: [.leading, .top])
        #else
        .ignoresSafeArea(.container, edges: .leading)
        #endif
        .onAppear {
            order = freshOrder(id)
            pages = window(id)
            page = id
        }
        // Swiped to a room: the pager laid out around it, in the same
        // order. Picked in the list (or a link, or a notification): there at
        // once, with the list's order as it is now.
        .onChange(of: id) { _, now in
            if now != swipedTo || !order.contains(now) { order = freshOrder(now) }
            swipedTo = nil
            pages = window(now)
            page = now
        }
        // A room came or went (waits for a swipe under way to end).
        .onChange(of: store.listModel.order) { _, _ in roomsChanged() }
        .onChange(of: swiping) { _, now in
            if !now, roomsMoved { roomsChanged() }
        }
    }

    private func roomsChanged() {
        guard !swiping else {
            roomsMoved = true
            return
        }
        roomsMoved = false
        if Set(store.listModel.order).union([id]) != Set(order) {
            order = freshOrder(id)
            pages = window(id)
        }
    }

    private func toggle(_ item: Inspect) {
        withAnimation(.spring(response: 0.4, dampingFraction: 0.86)) { inspecting = inspecting == item ? nil : item }
    }

    // MARK: The bar

    #if os(macOS)
    @ToolbarContentBuilder
    private var macToolbar: some ToolbarContent {
        ToolbarItemGroup(placement: .navigation) {
            if listHidden {
                RoomsMenu(current: id, open: open, showList: showList)
            }
        }
        // With no title drawn, the buttons keep to the right.
        if #available(macOS 26.0, *) {
            ToolbarSpacer(.flexible)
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
            // Few buttons, so More stays out of the overflow in a narrow
            // window; the full status is in More.
            FleetButton(open: inspecting == .computers) { toggle(.computers) }
            menu
        }
    }
    #else
    /// Floating buttons over the room, nothing behind them.
    private var bar: some View {
        HStack(spacing: 10) {
            if let back {
                Button(action: back) {
                    HStack(spacing: 4) {
                        Image(systemName: "chevron.backward").font(.system(size: 14, weight: .bold))
                        // Rooms (not messages) with something unread.
                        let news = store.news
                        let others = ([ChatHome.tend] + store.rooms).filter { $0 != id && (news[$0]?.unread ?? 0) > 0 }.count
                        if others > 0 {
                            Text("\(others)").font(.rounded(.caption, weight: .bold))
                        }
                    }
                    .foregroundStyle(tint ?? .primary)
                    .frame(minWidth: 36, minHeight: 36)
                    .padding(.horizontal, 4)
                    .background(.regularMaterial, in: Capsule())
                    .contentShape(Capsule())
                }
                .buttonStyle(Squishy())
                .accessibilityLabel("Rooms")
            } else if listHidden {
                RoomsMenu(current: id, open: open, showList: showList)
                    .foregroundStyle(tint ?? .primary)
                    .frame(width: 36, height: 36)
                    .background(.regularMaterial, in: Circle())
            }
            Spacer(minLength: 6)
            if let target {
                let open = inspecting == .screen(target.id)
                Button { toggle(.screen(target.id)) } label: {
                    Image(systemName: open ? "rectangle.inset.filled.on.rectangle" : "rectangle.on.rectangle")
                        .font(.system(size: 13, weight: .bold))
                        .foregroundStyle(tint ?? .primary)
                        .frame(width: 36, height: 36)
                        .background(.regularMaterial, in: Circle())
                        .contentShape(Circle())
                }
                .buttonStyle(Squishy())
                .accessibilityLabel(String(localized: "Screen of @\(target.handle)"))
            }
            menu
        }
        .padding(.horizontal, 12)
        .padding(.top, 4)
        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { barInset = $0 }
    }
    #endif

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
                .frame(width: 36, height: 36)
                .background(.regularMaterial, in: Circle())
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

    /// The window's title (Window menu, Mission Control); not drawn in the bar.
    private var name: String {
        if ended { return store.endedName(id) }
        guard let crew else { return "Tend" }
        return crew.single.map { "@\($0.handle)" } ?? crew.name
    }
}

/// One page: a room, read as far as reached the screen while it is the
/// one in front.
private struct RoomPage: View, Equatable {
    @Environment(ChatStore.self) private var store
    @Environment(\.scenePhase) private var phase
    let id: String
    /// In front (not the room next door, laid out beside it).
    let current: Bool
    let inset: CGFloat
    let open: (String) -> Void
    /// The first message you had not read when the room opened: a line
    /// marks it.
    @State private var unreadFrom: String?
    @State private var opened = false
    /// Read only as far as reached the screen: reading older lines higher
    /// up leaves new ones unread.
    @State private var end = EndInView()

    var body: some View {
        let top = RoomTop(headerHeight: 0, inset: inset, reveal: 0, tucked: { _ in })
        Group {
            if id == ChatHome.tend {
                TendRoom(go: open, top: top, unreadFrom: unreadFrom, atEnd: endChanged)
            } else {
                CrewRoom(crewID: id, go: open, top: top, unreadFrom: unreadFrom, atEnd: endChanged)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .onAppear {
            guard !opened else { return }
            opened = true
            unreadFrom = store.news[id]?.firstUnread
        }
        // Swiped in front: what shows is read.
        .onChange(of: current) { _, now in
            if now, phase == .active, let seq = end.reported { store.markRead(id, through: seq) }
        }
        // Back in the app: what came meanwhile gets its line, and is read
        // if the end shows, unless a notification takes you to another
        // room first.
        .task(id: PageTask(phase: phase, current: current)) {
            guard current, phase == .active, opened, (store.news[id]?.unread ?? 0) > 0 else { return }
            try? await Task.sleep(for: .milliseconds(700))
            guard !Task.isCancelled, phase == .active, current else { return }
            unreadFrom = store.news[id]?.firstUnread ?? unreadFrom
            if let seq = end.reported { store.markRead(id, through: seq) }
        }
    }

    /// The end shows (through message `seq`) or not (nil).
    private func endChanged(_ seq: Int?) {
        end.reported = seq
        if current, let seq, phase == .active { store.markRead(id, through: seq) }
    }

    /// What the catch-up after coming back depends on: leaving the front
    /// (or the app going away) cancels it.
    private struct PageTask: Equatable {
        var phase: ScenePhase
        var current: Bool
    }

    /// `open` is the window's and does not change what a page shows.
    nonisolated static func == (a: RoomPage, b: RoomPage) -> Bool {
        a.id == b.id && a.current == b.current && a.inset == b.inset
    }
}

/// The top of a room's conversation: its face, its name and how it is
/// doing. It scrolls with the room; the bar above stays clear.
struct RoomHeading: View {
    @Environment(ChatStore.self) private var store
    /// Nil: Tend's room.
    let room: String?

    var body: some View {
        let crew = room.flatMap { store.crew($0) }
        HStack(spacing: 12) {
            face(crew)
            VStack(alignment: .leading, spacing: 2) {
                Text(name(crew))
                    .font(.rounded(.title3, weight: .bold))
                    .foregroundStyle(.primary)
                    .lineLimit(1)
                if room == nil {
                    // Tend's room: the computers, a tap from their panel.
                    Button { inspect(.computers) } label: {
                        HStack(spacing: 3) {
                            Text(facts(crew))
                            Image(systemName: "chevron.right").font(.system(size: 8, weight: .bold))
                        }
                    }
                    .buttonStyle(.plain)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .accessibilityHint("Shows every computer")
                } else {
                    Text(facts(crew)).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            Spacer(minLength: 0)
        }
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isHeader)
    }

    @Environment(\.inspect) private var inspect

    @ViewBuilder
    private func face(_ crew: Crew?) -> some View {
        if let crew {
            if let helper = crew.single {
                InteractiveBlob(
                    look: helper.look, mood: helper.state.mood, size: 44, phase: helper.look.hue,
                    draggable: true, hop: store.sendPulse + (store.receivedPulse[helper.id] ?? 0)
                )
            } else {
                CrewFace(crew: crew, size: 44)
            }
        } else if room != nil {
            Image(systemName: "moon.zzz.fill")
                .font(.system(size: 17))
                .foregroundStyle(.secondary)
                .frame(width: 44, height: 44)
                .background(Theme.hairline, in: Circle())
        } else {
            TendMark(size: 42)
        }
    }

    private func name(_ crew: Crew?) -> String {
        guard let room else { return "Tend" }
        guard let crew else { return store.endedName(room) }
        return crew.single.map { "@\($0.handle)" } ?? crew.name
    }

    private func facts(_ crew: Crew?) -> String {
        guard let room else {
            let computers = store.computers.filter(\.online).count
            var parts: [String] = []
            if store.isDemo { parts.append(String(localized: "Demo")) }
            parts.append(String(localized: "\(computers) computers"))
            return parts.joined(separator: " · ")
        }
        guard let crew else { return String(localized: "\(ChatStore.host(ofRoom: room)) · Ended") }
        if let helper = crew.single {
            return [helper.host, helper.project, helper.state.label].compactMap { $0 }.joined(separator: " · ")
        }
        return [crew.host, String(localized: "\(crew.members.count) windows"), crew.state.label].joined(separator: " · ")
    }
}

extension View {
    /// The window's bar left clear: no title drawn, no background or line
    /// under it; the room scrolls up beneath its few buttons (macOS 15+).
    @ViewBuilder
    func clearTitleBar() -> some View {
        #if os(macOS)
        if #available(macOS 15.0, *) {
            self.toolbar(removing: .title)
                .toolbarBackgroundVisibility(.hidden, for: .windowToolbar)
                .background(NoTitlebarLine())
        } else {
            self.background(NoTitlebarLine())
        }
        #else
        self
        #endif
    }
}

#if os(macOS)
/// No line under the window's bar: the room runs up to the top edge.
private struct NoTitlebarLine: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView { Probe() }
    func updateNSView(_ view: NSView, context: Context) {}

    private final class Probe: NSView {
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            window?.titlebarSeparatorStyle = .none
        }
    }
}
#endif

/// A room's own coordinates: where its end and its viewport are, so the
/// room sliding sideways in the pager does not move them.
enum RoomSpace {
    static let name = "room"
}

/// What the pager's offsets depend on.
private struct Layout: Equatable {
    var width: CGFloat
    var leading: CGFloat
    var pages: [String]
    /// Laid out again once a swipe ends, never under one.
    var swiping: Bool
}

#if os(iOS)
/// Tells when a swipe between rooms has come to rest: only a swipe moves
/// the room in front, never the pager settling while it is laid out.
private struct SwipeEnds: ViewModifier {
    let page: String?
    /// A finger is on the pager, or it is still gliding from one.
    @Binding var swiping: Bool
    let ended: (String?) -> Void

    func body(content: Content) -> some View {
        content.onScrollPhaseChange { old, new in
            swiping = new == .interacting || new == .decelerating || new == .tracking
            if new == .idle, old != .idle, old != .animating { ended(page) }
        }
    }
}
#endif
