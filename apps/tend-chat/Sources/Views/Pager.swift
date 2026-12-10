// The chat as rooms side by side: Tend's room first, then one room per
// helper. Swipe to the next room, or jump: a face, a news card, a receipt,
// a notification or ⌘K. A jump can be undone with Back (⌘[); swipes are
// not remembered, so Back always means "where I was before that jump".
// The header is one floating glass bar; the row of room faces opens under
// it when you ask for it. Each room's top card (Tend's overview, a
// helper's summary) scrolls up under the bar and leaves a one-line
// version in it.
import SwiftUI

struct ChatPager: View {
    static let tend = "tend"

    @Environment(ChatStore.self) private var store
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var page: String?
    /// Rooms you jumped away from, newest last.
    @State private var history: [String] = []
    @State private var roomsOpen = false
    @State private var finding = false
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

    init(initial: String = ChatPager.tend, roomsOpen: Bool = false, history: [String] = []) {
        _page = State(initialValue: initial)
        _roomsOpen = State(initialValue: roomsOpen)
        _history = State(initialValue: history)
    }

    private var pages: [String] { [Self.tend] + store.rooms }
    private var current: String { page.flatMap { pages.contains($0) ? $0 : nil } ?? Self.tend }
    private var currentHelper: Helper? { current == Self.tend ? nil : store.helper(current) }
    private var showRooms: Bool { roomsOpen || store.prefs.roomsAlwaysShown }

    var body: some View {
        ScrollView(.horizontal) {
            LazyHStack(spacing: 0) {
                ForEach(pages, id: \.self) { id in
                    Group {
                        if id == Self.tend {
                            TendRoom(go: { jump(to: $0) }, top: topSlot(id))
                        } else {
                            HelperRoom(helperID: id, go: { jump(to: $0) }, top: topSlot(id))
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
            Composer(thread: currentHelper?.id)
                .environment(\.roomLook, currentHelper?.look)
        }
        #if os(iOS)
        .toolbar(.hidden, for: .navigationBar)
        .sheet(isPresented: $showSettings) { SettingsView(standalone: true) }
        #endif
        .sheet(isPresented: $showPairing) { PairingView() }
        .sheet(isPresented: $finding) { RoomFinder(pages: pages) { jump(to: $0) } }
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
        .onChange(of: current) { old, new in
            // A reply being written in Tend's room keeps its helper.
            // (Saved every time, nil included: a reply you cancelled stays
            // cancelled.)
            if old == Self.tend {
                store.drafts[old, default: Draft()].replyTo = store.replyTarget
            }
            // Even if that helper has left since: the composer then says so
            // and holds the message, rather than turning it into a new task.
            store.replyTarget = new == Self.tend ? store.drafts[new]?.replyTo : nil
            if !store.prefs.roomsAlwaysShown { withAnimation(.spring(response: 0.4, dampingFraction: 0.85)) { roomsOpen = false } }
        }
        .focusedSceneValue(\.pager, actions)
    }

    // MARK: Moving

    /// A jump you may want to undo: remembered for Back.
    private func jump(to id: String) {
        guard id != current, pages.contains(id) else { return }
        history.append(current)
        if history.count > 30 { history.removeFirst() }
        move(to: id)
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

    private var actions: PagerActions {
        PagerActions(
            canBack: backTarget != nil,
            back: back,
            previous: { step(-1) },
            next: { step(1) },
            room: { index in if index < pages.count { jump(to: pages[index]) } },
            find: { finding = true },
            toggleRooms: { withAnimation(.spring(response: 0.4, dampingFraction: 0.82)) { roomsOpen.toggle() } },
            lookAgain: currentHelper.map { helper in { Task { await store.look(at: helper.id) } } }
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
                    Text(currentHelper.map { "@\($0.handle)" } ?? "Tend")
                        .font(.rounded(.headline, weight: .bold))
                        .foregroundStyle(currentHelper.map { Theme.tint($0.look) } ?? .primary)
                        .lineLimit(1)
                    if tucked.contains(current) {
                        Button { reveal[current, default: 0] += 1 } label: {
                            HStack(spacing: 4) {
                                Image(systemName: currentHelper == nil ? "square.grid.2x2" : "text.alignleft").font(.system(size: 9, weight: .bold))
                                Text(compactSummary).lineLimit(1)
                            }
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                        .transition(.opacity.combined(with: .move(edge: .bottom)))
                        .accessibilityHint("Shows the summary")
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
                roomsButton
                menu
            }
            if showRooms {
                RoomTabs(pages: pages, current: current, go: { jump(to: $0) })
                    .transition(.asymmetric(insertion: .opacity.combined(with: .move(edge: .top)), removal: .opacity))
            }
        }
        .animation(.spring(response: 0.4, dampingFraction: 0.82), value: current)
        .animation(.spring(response: 0.4, dampingFraction: 0.82), value: showRooms)
        .animation(.spring(response: 0.4, dampingFraction: 0.82), value: backTarget)
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .glassCard(cornerRadius: 24, tint: currentHelper.map { Theme.tint($0.look) })
        .padding(.horizontal, 10)
        .padding(.top, 4)
        .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
            headerHeight = frame.maxY
            headerInset = frame.height
        }
    }

    @ViewBuilder
    private var face: some View {
        if let helper = currentHelper {
            InteractiveBlob(
                look: helper.look, mood: helper.state.mood, size: 36, phase: helper.look.hue,
                gaze: store.composing ? CGSize(width: 0.2, height: 0.9) : .zero,
                draggable: true, hop: store.sendPulse + (store.receivedPulse[helper.id] ?? 0)
            )
        } else {
            TendMark(size: 34)
        }
    }

    private func backButton(_ previous: String) -> some View {
        let helper = previous == Self.tend ? nil : store.helper(previous)
        return Button(action: back) {
            HStack(spacing: 3) {
                Image(systemName: "chevron.backward").font(.system(size: 12, weight: .bold))
                if let helper {
                    TendBlob(look: helper.look, mood: helper.state.mood, size: 18, live: false)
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
        .accessibilityLabel(String(localized: "Back to \(helper.map { "@\($0.handle)" } ?? "Tend")"))
    }

    /// The rooms, folded: up to three faces (who needs you first) and a
    /// count. Tap to open the row of rooms.
    private var roomsButton: some View {
        let helpers = HelperOrder.sorted(store.rooms.compactMap { store.helper($0) })
        let waiting = helpers.filter { $0.state == .needsYou }.count
        return Button { actions.toggleRooms() } label: {
            HStack(spacing: 4) {
                if showRooms && !store.prefs.roomsAlwaysShown {
                    Image(systemName: "chevron.up").font(.system(size: 11, weight: .bold)).foregroundStyle(.secondary)
                } else {
                    HStack(spacing: -7) {
                        ForEach(Array(helpers.prefix(3).enumerated()), id: \.element.id) { index, helper in
                            TendBlob(look: helper.look, mood: helper.state.mood, size: 22, live: false)
                                .zIndex(Double(3 - index))
                        }
                    }
                    Text("\(helpers.count)").font(.rounded(.caption2, weight: .bold)).foregroundStyle(.secondary)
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
        .help("Rooms (⌘K to find one)")
        .accessibilityLabel(String(localized: "\(helpers.count) helpers, \(waiting) need you"))
    }

    private var menu: some View {
        Menu {
            Section {
                Button { finding = true } label: { Label("Find a Room…", systemImage: "magnifyingglass") }
                if backTarget != nil {
                    Button(action: back) { Label("Back", systemImage: "chevron.backward") }
                }
                Menu {
                    ForEach(Array(pages.enumerated()), id: \.element) { index, id in
                        Button { jump(to: id) } label: { Text(roomName(id)) }
                    }
                } label: { Label("Go to", systemImage: "rectangle.stack") }
            }
            if let helper = currentHelper {
                Section("@\(helper.handle)") {
                    Button { Task { await store.look(at: helper.id) } } label: { Label("Look at Its Screen Again", systemImage: "arrow.clockwise") }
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
                .foregroundStyle(currentHelper.map { Theme.tint($0.look) } ?? .primary)
                .frame(width: 32, height: 32)
                .background(Theme.hairline, in: Circle())
                .contentShape(Circle())
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
    }

    private func roomName(_ id: String) -> String {
        id == Self.tend ? "Tend" : store.helper(id).map { "@\($0.handle)" } ?? id
    }

    private var subtitle: String {
        if let helper = currentHelper {
            return [helper.host, helper.project, helper.state.label].compactMap { $0 }.joined(separator: " · ")
        }
        let computers = store.computers.filter(\.online).count
        var parts: [String] = []
        if store.isDemo { parts.append(String(localized: "Demo")) }
        parts.append(String(localized: "\(computers) computers"))
        return parts.joined(separator: " · ")
    }

    /// The top card in one line, once it has scrolled away.
    private var compactSummary: String {
        if let helper = currentHelper { return SummaryCard.summary(of: helper) }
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

/// The faces of every room: Tend, then each helper. The current one shows
/// its name; one that needs you carries an orange dot.
private struct RoomTabs: View {
    @Environment(ChatStore.self) private var store
    let pages: [String]
    let current: String
    let go: (String) -> Void

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 4) {
                    ForEach(Array(pages.enumerated()), id: \.element) { index, id in
                        tab(id, index: index).id(id)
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
        let helper = id == ChatPager.tend ? nil : store.helper(id)
        let selected = id == current
        let tint = helper.map { Theme.tint($0.look) } ?? Color.primary
        return Button { go(id) } label: {
            HStack(spacing: 5) {
                Group {
                    if let helper {
                        InteractiveBlob(look: helper.look, mood: helper.state.mood, size: 24, phase: helper.look.hue, hop: store.receivedPulse[id] ?? 0, live: false) { go(id) }
                    } else {
                        TendMark(size: 22)
                    }
                }
                .overlay(alignment: .topTrailing) {
                    if helper?.state == .needsYou {
                        Circle().fill(Color.orange).frame(width: 7, height: 7)
                            .overlay(Circle().stroke(Theme.paper, lineWidth: 1.5))
                    }
                }
                if selected {
                    Text(helper.map { "@\($0.handle)" } ?? "Tend")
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
        .help(index < 9 ? "⌘\(index + 1)" : "")
        .accessibilityLabel(helper.map { "@\($0.handle), \($0.state.label)" } ?? "Tend")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// ⌘K: type a few letters of a handle, a computer or a project; Return
/// opens the first match.
struct RoomFinder: View {
    @Environment(ChatStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    let pages: [String]
    let go: (String) -> Void
    @State private var query = ""
    @FocusState private var focused: Bool

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                TextField("Find a room", text: $query)
                    .textFieldStyle(.plain)
                    .font(.rounded(.title3))
                    .focused($focused)
                    .onSubmit { if let first = matches.first { pick(first) } }
            }
            .padding(16)
            Divider()
            ScrollView {
                LazyVStack(spacing: 2) {
                    ForEach(matches, id: \.self) { id in
                        Button { pick(id) } label: { row(id) }
                            .buttonStyle(.plain)
                    }
                }
                .padding(8)
            }
        }
        .frame(minWidth: 360, minHeight: 380)
        .presentationDetents([.medium, .large])
        .onAppear { focused = true }
        #if os(macOS)
        .onExitCommand { dismiss() }
        #endif
    }

    private var matches: [String] {
        let needle = query.trimmingCharacters(in: .whitespaces).lowercased()
        guard !needle.isEmpty else { return pages }
        return pages.filter { id in
            if id == ChatPager.tend { return "tend".contains(needle) }
            guard let helper = store.helper(id) else { return false }
            return [helper.handle, helper.title, helper.host, helper.project ?? ""].contains { $0.lowercased().contains(needle) }
        }
    }

    private func pick(_ id: String) {
        dismiss()
        go(id)
    }

    private func row(_ id: String) -> some View {
        let helper = id == ChatPager.tend ? nil : store.helper(id)
        return HStack(spacing: 10) {
            if let helper {
                TendBlob(look: helper.look, mood: helper.state.mood, size: 30, live: false)
            } else {
                TendMark(size: 28)
            }
            VStack(alignment: .leading, spacing: 1) {
                Text(helper.map { "@\($0.handle)" } ?? "Tend").font(.rounded(.subheadline, weight: .semibold))
                    .foregroundStyle(helper.map { Theme.tint($0.look) } ?? .primary)
                Text(helper.map { "\($0.title) · \($0.host)" } ?? String(localized: "Your helpers' news, new tasks"))
                    .font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
            Spacer()
            if let helper {
                Text(helper.state.label).font(.rounded(.caption2, weight: .bold))
                    .foregroundStyle(helper.state == .needsYou ? Color.orange : .secondary)
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 7)
        .contentShape(Rectangle())
        .background(id == matches.first && !query.isEmpty ? Theme.hairline : .clear, in: RoundedRectangle(cornerRadius: 10))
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
            Button("Find a Room…") { pager?.find() }
                .keyboardShortcut("k", modifiers: .command)
                .disabled(pager == nil)
            Button("Show or Hide Rooms") { pager?.toggleRooms() }
                .keyboardShortcut("r", modifiers: [.command, .shift])
                .disabled(pager == nil)
            Button("Look at Its Screen Again") { pager?.lookAgain?() }
                .keyboardShortcut("r", modifiers: .command)
                .disabled(pager?.lookAgain == nil)
        }
    }
}
