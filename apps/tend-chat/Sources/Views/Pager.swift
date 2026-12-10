// The chat as rooms side by side: Tend's room first, then one room per
// tmux session (its helpers, one per window, share it). Swipe to the next
// room, or jump: a face, a news card, a receipt, a notification or the
// search (⌘K). A jump can be undone with Back (⌘[); swipes are not
// remembered, so Back always means "where I was before that jump".
// The header is one floating glass bar; the rooms panel (search, each
// computer, every room's face) opens under it when you ask for it. Each
// room's top card scrolls up under the bar and leaves a one-line version
// in it. Big things (every computer, the full status, a screen) open in a
// side panel beside the chat.
import SwiftUI

struct ChatPager: View {
    static let tend = "tend"

    @Environment(ChatStore.self) private var store
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var sizeClass
    #endif
    @State private var page: String?
    /// Rooms you jumped away from, newest last.
    @State private var history: [String] = []
    @State private var roomsOpen = false
    @State private var query = ""
    /// Only this computer's rooms in the panel.
    @State private var onComputer: String?
    @FocusState private var searching: Bool
    @State private var inspecting: Inspect?
    @State private var showPairing = false
    @State private var showSettings = false
    @State private var customizing: String?
    /// Rooms whose top card has scrolled up under the header.
    @State private var tucked: Set<String> = []
    /// Bumped to scroll a room back to its top card.
    @State private var reveal: [String: Int] = [:]
    /// Where the header ends on screen, and how much room it takes.
    @State private var headerHeight: CGFloat = 80
    @State private var headerInset: CGFloat = 64

    init(initial: String = ChatPager.tend, roomsOpen: Bool = false, history: [String] = [], inspecting: Inspect? = nil) {
        _page = State(initialValue: initial)
        _roomsOpen = State(initialValue: roomsOpen)
        _history = State(initialValue: history)
        _inspecting = State(initialValue: inspecting)
    }

    private var pages: [String] { [Self.tend] + store.rooms }
    private var current: String { page.flatMap { pages.contains($0) ? $0 : nil } ?? Self.tend }
    private var currentCrew: Crew? { current == Self.tend ? nil : store.crew(current) }
    /// Who a message typed here goes to.
    private var currentTarget: Helper? { currentCrew.flatMap { store.target(in: $0) } }
    private var showRooms: Bool { roomsOpen || store.prefs.roomsAlwaysShown }
    private var compact: Bool {
        #if os(iOS)
        sizeClass == .compact
        #else
        false
        #endif
    }

    var body: some View {
        #if os(macOS)
        // On the Mac the side panel is a plain column of paper: the
        // system inspector draws it vibrant, which greys out its colours.
        HStack(spacing: 0) {
            pager
            if let inspecting {
                Divider()
                panel(inspecting)
                    .frame(width: 360)
                    .transition(.move(edge: .trailing).combined(with: .opacity))
            }
        }
        #else
        pager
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
            if compact { inspecting = nil }
            jump(to: id)
        }, close: { withAnimation(.spring(response: 0.4, dampingFraction: 0.86)) { inspecting = nil } })
    }

    private var pager: some View {
        ScrollView(.horizontal) {
            LazyHStack(spacing: 0) {
                ForEach(pages, id: \.self) { id in
                    Group {
                        if id == Self.tend {
                            TendRoom(go: { jump(to: $0) }, top: topSlot(id))
                        } else {
                            CrewRoom(crewID: id, go: { jump(to: $0) }, top: topSlot(id))
                        }
                    }
                    .containerRelativeFrame(.horizontal)
                    .scrollTransition(.interactive, axis: .horizontal) { content, phase in
                        content
                            .scaleEffect(1 - abs(phase.value) * 0.06)
                            .opacity(1 - abs(phase.value) * 0.4)
                    }
                    .id(id)
                }
            }
            .scrollTargetLayout()
        }
        .scrollTargetBehavior(.paging)
        .scrollPosition(id: $page)
        .scrollIndicators(.hidden)
        .background(Theme.paper.ignoresSafeArea())
        .overlay(alignment: .top) { header }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            Composer(room: currentCrew?.id, thread: currentTarget?.id)
                .environment(\.roomLook, currentCrew?.look)
        }
        .environment(\.inspect) { item in
            withAnimation(.spring(response: 0.4, dampingFraction: 0.86)) { inspecting = item }
        }
        #if os(iOS)
        .toolbar(.hidden, for: .navigationBar)
        .sheet(isPresented: $showSettings) { SettingsView(standalone: true) }
        #endif
        .sheet(isPresented: $showPairing) { PairingView() }
        .sheet(item: Binding(get: { customizing.map(SheetID.init) }, set: { customizing = $0?.id })) { HelperStyleSheet(helperID: $0.id) }
        .tendFeedback(.impact(flexibility: .soft, intensity: 0.5), trigger: store.arrivalPulse)
        .tendFeedback(.selection, trigger: current)
        .onChange(of: store.openRequest, initial: true) { _, helper in
            guard let helper else { return }
            store.openRequest = nil
            jump(to: helper)
        }
        .onChange(of: store.rooms) { _, rooms in
            history.removeAll { $0 != Self.tend && !rooms.contains($0) }
            if let page, page != Self.tend, !rooms.contains(page) { move(to: Self.tend) }
        }
        .onChange(of: current) { _, _ in
            if !store.prefs.roomsAlwaysShown, !searching { withAnimation(.spring(response: 0.4, dampingFraction: 0.85)) { roomsOpen = false } }
            query = ""
        }
        .focusedSceneValue(\.pager, actions)
    }

    // MARK: Moving

    /// A room, or a helper: its room, with it picked to talk to.
    private func room(for id: String) -> String? {
        if pages.contains(id) { return id }
        guard let helper = store.helper(id), pages.contains(helper.roomID) else { return nil }
        // A draft being written there keeps its helper: going somewhere
        // (here or in another window) only picks when nothing is written.
        if store.drafts[helper.roomID]?.isEmpty != false { store.pick(helper.id, in: helper.roomID) }
        return helper.roomID
    }

    /// A jump you may want to undo: remembered for Back.
    private func jump(to id: String) {
        guard let room = room(for: id), room != current else { return }
        history.append(current)
        if history.count > 30 { history.removeFirst() }
        move(to: room)
    }

    private func move(to id: String) {
        withAnimation(reduceMotion ? .easeInOut(duration: 0.2) : .spring(response: 0.5, dampingFraction: 0.86)) { page = id }
    }

    /// Where Back goes: the newest remembered room that still exists and
    /// is not the one on screen. The button shows exactly this.
    private var backTarget: String? {
        history.last { pages.contains($0) && $0 != current }
    }

    private func back() {
        guard let target = backTarget, let index = history.lastIndex(of: target) else { return }
        history.removeSubrange(index...)
        move(to: target)
    }

    private func step(_ by: Int) {
        guard let index = pages.firstIndex(of: current) else { return }
        move(to: pages[max(0, min(pages.count - 1, index + by))])
    }

    private func find() {
        withAnimation(.spring(response: 0.4, dampingFraction: 0.82)) { roomsOpen = true }
        searching = true
    }

    private func toggle(_ item: Inspect) {
        withAnimation(.spring(response: 0.4, dampingFraction: 0.86)) { inspecting = inspecting == item ? nil : item }
    }

    private var actions: PagerActions {
        PagerActions(
            canBack: backTarget != nil,
            back: back,
            previous: { step(-1) },
            next: { step(1) },
            room: { index in if index < pages.count { jump(to: pages[index]) } },
            find: find,
            toggleRooms: { withAnimation(.spring(response: 0.4, dampingFraction: 0.82)) { roomsOpen.toggle() } },
            lookAgain: currentTarget.map { helper in { toggle(.screen(helper.id)) } },
            computers: { toggle(.computers) }
        )
    }

    private func topSlot(_ id: String) -> RoomTop {
        RoomTop(
            headerHeight: headerHeight,
            inset: headerInset,
            reveal: reveal[id] ?? 0,
            tucked: { now in
                if now != tucked.contains(id) {
                    withAnimation(.spring(response: 0.35, dampingFraction: 0.9)) {
                        if now { tucked.insert(id) } else { tucked.remove(id) }
                    }
                }
            }
        )
    }

    // MARK: Header

    private var tint: Color? { currentCrew.map { Theme.tint($0.look) } }

    private var header: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 10) {
                if let previous = backTarget {
                    backButton(previous).transition(.scale(scale: 0.6).combined(with: .opacity))
                }
                face
                    .id("face-\(current)")
                    .transition(.scale(scale: 0.6).combined(with: .opacity))
                VStack(alignment: .leading, spacing: 1) {
                    Text(roomName(current))
                        .font(.rounded(.headline, weight: .bold))
                        .foregroundStyle(tint ?? .primary)
                        .lineLimit(1)
                    if tucked.contains(current) {
                        Button { reveal[current, default: 0] += 1 } label: {
                            HStack(spacing: 4) {
                                Image(systemName: currentCrew == nil ? "square.grid.2x2" : "text.alignleft").font(.system(size: 9, weight: .bold))
                                Text(compactSummary).lineLimit(1)
                            }
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                        .transition(.opacity.combined(with: .move(edge: .bottom)))
                        .accessibilityHint("Shows the summary")
                    } else if currentCrew == nil {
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
                .id("title-\(current)")
                .transition(.opacity.combined(with: .offset(y: 4)))
                Spacer(minLength: 6)
                if let target = currentTarget {
                    screenButton(target)
                }
                roomsButton
                menu
            }
            if showRooms {
                roomsPanel
                    .transition(.asymmetric(insertion: .opacity.combined(with: .move(edge: .top)), removal: .opacity))
            }
        }
        .animation(.spring(response: 0.4, dampingFraction: 0.82), value: current)
        .animation(.spring(response: 0.4, dampingFraction: 0.82), value: showRooms)
        .animation(.spring(response: 0.4, dampingFraction: 0.82), value: backTarget)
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

    @ViewBuilder
    private var face: some View {
        if let crew = currentCrew {
            if let helper = crew.single {
                InteractiveBlob(
                    look: helper.look, mood: helper.state.mood, size: 36, phase: helper.look.hue,
                    gaze: store.composing ? CGSize(width: 0.2, height: 0.9) : .zero,
                    draggable: true, hop: store.sendPulse + (store.receivedPulse[helper.id] ?? 0)
                )
            } else {
                CrewFace(crew: crew, size: 36)
            }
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

    private func backButton(_ previous: String) -> some View {
        let crew = previous == Self.tend ? nil : store.crew(previous)
        return Button(action: back) {
            HStack(spacing: 3) {
                Image(systemName: "chevron.backward").font(.system(size: 12, weight: .bold))
                if let crew {
                    CrewFace(crew: crew, size: 18)
                } else {
                    TendMark(size: 16)
                }
            }
            .foregroundStyle(.secondary)
            .frame(height: 32)
            .padding(.horizontal, 6)
            .background(Theme.hairline, in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(Squishy())
        .help("Back (⌘[)")
        .accessibilityLabel(String(localized: "Back to \(roomName(previous))"))
    }

    /// The rooms, folded: up to three faces (who needs you first) and a
    /// count. Tap to open the rooms panel.
    private var roomsButton: some View {
        let crews = store.crews
        let rooms = store.rooms.compactMap { crews[$0] }
        let ranked = rooms.sorted { HelperOrder.rank($0.state) < HelperOrder.rank($1.state) }
        let waiting = rooms.reduce(0) { $0 + $1.waiting }
        return Button { actions.toggleRooms() } label: {
            HStack(spacing: 4) {
                if showRooms && !store.prefs.roomsAlwaysShown {
                    Image(systemName: "chevron.up").font(.system(size: 11, weight: .bold)).foregroundStyle(.secondary)
                } else {
                    HStack(spacing: -7) {
                        ForEach(Array(ranked.prefix(3).enumerated()), id: \.element.id) { index, crew in
                            CrewFace(crew: crew, size: 22).zIndex(Double(3 - index))
                        }
                    }
                    Text("\(rooms.count)").font(.rounded(.caption2, weight: .bold)).foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, 7)
            .frame(height: 32)
            .background(Theme.hairline, in: Capsule())
            .overlay(alignment: .topTrailing) {
                if waiting > 0, !showRooms {
                    Text("\(waiting)")
                        .font(.system(size: 9, weight: .heavy, design: .rounded))
                        .foregroundStyle(.white)
                        .frame(minWidth: 15, minHeight: 15)
                        .background(Color.orange, in: Capsule())
                        .offset(x: 4, y: -4)
                }
            }
            .contentShape(Capsule())
        }
        .buttonStyle(Squishy())
        .disabled(store.prefs.roomsAlwaysShown)
        .help("Rooms (⌘K to search)")
        .accessibilityLabel(String(localized: "\(rooms.count) rooms, \(waiting) need you"))
    }

    // MARK: Rooms panel

    /// Search, each computer, and every room's face.
    private var roomsPanel: some View {
        let crews = store.crews
        let shown = pages.filter { id in
            guard let computer = onComputer else { return true }
            return id == Self.tend || crews[id]?.host == computer
        }
        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass").font(.system(size: 12, weight: .bold)).foregroundStyle(.secondary)
                TextField("Find a room, helper or computer", text: $query)
                    .textFieldStyle(.plain)
                    .font(.rounded(.subheadline))
                    .focused($searching)
                    .onSubmit { if let first = matches(crews).first { jump(to: first.id); searching = false } }
                    #if os(macOS)
                    .onExitCommand { query = ""; searching = false }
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
            computerChips(crews)
            if query.trimmingCharacters(in: .whitespaces).isEmpty {
                RoomTabs(pages: shown, numbering: pages, crews: crews, current: current, go: { jump(to: $0) })
            } else {
                let found = matches(crews)
                if found.isEmpty {
                    Text("No room or helper matches.").font(.caption).foregroundStyle(.secondary).padding(.vertical, 4)
                }
                ForEach(found.prefix(6)) { match in
                    Button { jump(to: match.id); searching = false } label: { matchRow(match, crews: crews) }
                        .buttonStyle(Squishy())
                }
            }
        }
    }

    private func computerChips(_ crews: [String: Crew]) -> some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 5) {
                chip(nil, label: String(localized: "All"), online: true, count: store.rooms.count)
                ForEach(store.computers) { computer in
                    chip(computer.alias, label: computer.displayName, online: computer.online, count: crews.values.filter { $0.host == computer.alias }.count)
                }
                Button { toggle(.computers) } label: {
                    Image(systemName: "sidebar.right")
                        .font(.system(size: 11, weight: .bold))
                        .foregroundStyle(.secondary)
                        .frame(width: 26, height: 24)
                        .background(Theme.hairline, in: Capsule())
                }
                .buttonStyle(.plain)
                .help("Every computer, beside the chat")
                .accessibilityLabel("Show every computer")
            }
        }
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
        .accessibilityAddTraits(selected ? .isSelected : [])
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
        if "tend".contains(needle) { found.append(Match(id: Self.tend, helper: nil, crew: nil)) }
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

    private func matchRow(_ match: Match, crews: [String: Crew]) -> some View {
        HStack(spacing: 10) {
            if let helper = match.helper {
                TendBlob(look: helper.look, mood: helper.state.mood, size: 26, live: false)
            } else if let crew = match.crew {
                CrewFace(crew: crew, size: 26)
            } else {
                TendMark(size: 24)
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
        .padding(.horizontal, 6).padding(.vertical, 4)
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
            Section {
                Button(action: find) { Label("Find a Room…", systemImage: "magnifyingglass") }
                Button { toggle(.computers) } label: { Label("Computers", systemImage: "desktopcomputer") }
                Button { toggle(.status) } label: { Label("What Everyone Is Doing", systemImage: "list.bullet.rectangle") }
                if backTarget != nil {
                    Button(action: back) { Label("Back", systemImage: "chevron.backward") }
                }
                Menu {
                    let crews = store.crews
                    ForEach(pages, id: \.self) { id in
                        Button { jump(to: id) } label: { Text(roomName(id, crews[id])) }
                    }
                } label: { Label("Go to", systemImage: "rectangle.stack") }
            }
            if let helper = currentTarget {
                Section("@\(helper.handle)") {
                    Button { toggle(.screen(helper.id)) } label: { Label("Look at Its Screen", systemImage: "rectangle.on.rectangle") }
                    Button { store.prefs.setStyle(helper.id) { $0.muted.toggle() } } label: {
                        store.prefs.style(helper.id).muted
                            ? Label("Show Its News in Tend's Room", systemImage: "bell")
                            : Label("Keep Its News in This Room", systemImage: "bell.slash")
                    }
                    Button { customizing = helper.id } label: { Label("Customize…", systemImage: "paintbrush") }
                }
            }
            Section {
                #if os(macOS)
                SettingsLink { Label("Settings…", systemImage: "gearshape") }
                #else
                Button { showSettings = true } label: { Label("Settings", systemImage: "gearshape") }
                #endif
                if store.isDemo {
                    Button { showPairing = true } label: { Label("Connect to Your Dashboard…", systemImage: "link") }
                }
            }
        } label: {
            Image(systemName: "ellipsis")
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(tint ?? .primary)
                .frame(width: 32, height: 32)
                .background(Theme.hairline, in: Circle())
                .contentShape(Circle())
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
    }

    private func roomName(_ id: String, _ known: Crew? = nil) -> String {
        guard id != Self.tend else { return "Tend" }
        guard let crew = known ?? store.crew(id) else { return id }
        return crew.single.map { "@\($0.handle)" } ?? crew.name
    }

    private var subtitle: String {
        if let crew = currentCrew {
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
        if let crew = currentCrew {
            if let helper = crew.single { return SummaryCard.summary(of: helper) }
            return crew.members.map { "@\($0.handle) \($0.state.label)" }.joined(separator: " · ")
        }
        return FleetOverview.line(store)
    }
}

// MARK: Pieces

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

/// The faces of every room: Tend, then each session. The current one shows
/// its name; one with a helper that needs you carries an orange dot.
private struct RoomTabs: View {
    @Environment(ChatStore.self) private var store
    let pages: [String]
    /// Every room in order: ⌘1–9 count these, not the filtered row.
    let numbering: [String]
    /// Every room, worked out once for the whole row.
    let crews: [String: Crew]
    let current: String
    let go: (String) -> Void

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 4) {
                    ForEach(pages, id: \.self) { id in
                        tab(id, index: numbering.firstIndex(of: id) ?? Int.max).id(id)
                    }
                }
                .padding(2)
            }
            .onAppear { proxy.scrollTo(current, anchor: .center) }
            .onChange(of: current) { _, id in
                withAnimation(.spring(response: 0.45, dampingFraction: 0.85)) { proxy.scrollTo(id, anchor: .center) }
            }
        }
        .animation(.spring(response: 0.4, dampingFraction: 0.78), value: current)
        .animation(.spring(response: 0.45, dampingFraction: 0.8), value: pages)
    }

    private func tab(_ id: String, index: Int) -> some View {
        let crew = id == ChatPager.tend ? nil : crews[id]
        let selected = id == current
        let tint = crew.map { Theme.tint($0.look) } ?? Color.primary
        let name = crew.map { $0.single.map { "@\($0.handle)" } ?? $0.name } ?? "Tend"
        return Button { go(id) } label: {
            HStack(spacing: 5) {
                Group {
                    if let crew {
                        CrewFace(crew: crew, size: 24)
                    } else {
                        TendMark(size: 22)
                    }
                }
                .overlay(alignment: .topTrailing) {
                    if (crew?.waiting ?? 0) > 0 {
                        Circle().fill(Color.orange).frame(width: 7, height: 7)
                            .overlay(Circle().stroke(Theme.paper, lineWidth: 1.5))
                    }
                }
                if selected {
                    Text(name)
                        .font(.rounded(.caption, weight: .bold))
                        .foregroundStyle(tint)
                        .lineLimit(1)
                        .fixedSize()
                        .transition(.opacity.combined(with: .scale(scale: 0.8, anchor: .leading)))
                }
            }
            .padding(.leading, 4)
            .padding(.trailing, selected ? 10 : 4)
            .padding(.vertical, 3)
            .background {
                if selected {
                    Capsule().fill(tint.opacity(0.12))
                }
            }
        }
        .buttonStyle(Squishy())
        .help(index < 9 ? "\(name) ⌘\(index + 1)" : name)
        .accessibilityLabel(crew.map { "\(name), \($0.state.label)" } ?? "Tend")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

// MARK: Keyboard

/// What the Go menu (and its shortcuts) can do in the focused window.
struct PagerActions {
    var canBack: Bool
    var back: () -> Void
    var previous: () -> Void
    var next: () -> Void
    var room: (Int) -> Void
    var find: () -> Void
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
            Button("Back") { pager?.back() }
                .keyboardShortcut("[", modifiers: .command)
                .disabled(pager?.canBack != true)
            Button("Previous Room") { pager?.previous() }
                .keyboardShortcut(.leftArrow, modifiers: [.command, .option])
                .disabled(pager == nil)
            Button("Next Room") { pager?.next() }
                .keyboardShortcut(.rightArrow, modifiers: [.command, .option])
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
            Button("Show or Hide Rooms") { pager?.toggleRooms() }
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
