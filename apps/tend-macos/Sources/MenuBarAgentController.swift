import AppKit
import Combine
import SwiftUI

/// A single status item owns the entire cluster. On macOS 26 the real menu
/// bar is rendered by the system: read screen coordinates, not tracking areas
/// or the status button's event.locationInWindow. Mouse-moved monitors need no
/// privacy permission; near a menu bar they say when to read the pointer, and
/// a slow timer falls back to polling whenever a move arrives without an event.
@MainActor
final class TendMenuBarAgentController: NSObject, NSPopoverDelegate {
    private let model: AppModel
    private let state = TendMenuBarState()
    private let item: NSStatusItem
    private var subscriptions: Set<AnyCancellable> = []
    private var order = TendMenuBarAgentOrder()
    private var candidates: [TendMenuBarAgent] = []
    private var chips: [TendMenuBarChip] = []
    private var availableChips: [TendMenuBarChip] = []
    private var overflow = 0
    private var configuredAgentLimit = TendPreferences.menuBarAgentLimit()
    private var grouping = TendMenuBarGrouping(rawValue: UserDefaults.standard.string(forKey: TendPreferences.menuBarGroupingKey) ?? "") ?? .agent
    private var hostIcons = TendHostIcons.all()
    private let registry = TendModuleRegistry.shared
    private var selectedChipID: String?
    private var cardDestination: String?
    private var showAasChip = UserDefaults.standard.object(forKey: TendPreferences.menuBarAasChipKey) as? Bool ?? true
    private var focus: Int?
    private var pointerInside = false
    private var pointerOnChip = false
    private var foldIntent = TendMenuBarFoldIntent()
    private var lastPoint: NSPoint?
    private var menuBarBands: [NSRect]?
    private var timer: Timer?
    private var popover: NSPopover?
    private var keyMonitor: Any?
    private var peek: NSPanel?
    private var focusSince = Date()
    private var previousLook: NSAppearance.Name?
    private var appearanceObservation: NSKeyValueObservation?
    private var closingClick: (destination: String?, at: Date)?
    private var animationFrom: [CGFloat] = []
    private var positions: [CGFloat] = []
    /// The unfolded capsule's width. Measuring it lays out every chip's
    /// label, and most refreshes never unfold one, so it is measured on
    /// first use after the folded chips change.
    private var pillWidth: CGFloat {
        if let chips = pillWidthChips {
            pillWidthChips = nil
            measuredPillWidth = TendMenuBarAgentRenderer.pillWidth(chips)
        }
        return measuredPillWidth
    }
    private var pillWidthChips: [TendMenuBarChip]?
    private var measuredPillWidth = TendMenuBarGeometry.disc
    /// What the last refresh was built from; an unchanged snapshot skips.
    private var lastInputs: TendMenuBarInputs?
    /// The folded agents of `executionRevision`, so an unread, connection
    /// or usage change does not rebuild them from every hosted agent.
    private var inputAgents: (revision: UInt64, agents: [TendMenuBarInputs.Agent])?
    /// Uptime of the last pointer move seen; at rest the timer stops.
    private var lastMoveAt = ProcessInfo.processInfo.systemUptime
    /// The pointer rests: mouse-moved monitors, not the timer, wake hover.
    private var resting = false
    /// Uptime when the timer last found a move the monitors missed.
    private var lastMissAt = -TimeInterval.infinity
    /// Caps and usage may expire without a new daemon snapshot.
    private var statusTimer: Timer?
    /// A refresh was asked for by something other than a Fleet snapshot.
    private var refreshForced = false
    private var drawnPillWidth = TendMenuBarGeometry.disc
    private var lead: CGFloat = 0
    private var animationPillFrom = TendMenuBarGeometry.disc
    private var animationLeadFrom: CGFloat = 0
    private var markOpacity: CGFloat = 1
    private var animationMarkFrom: CGFloat = 1
    private var animationStarted: Date?
    private var statusRefreshAt = Date()
    private var observers: [NSObjectProtocol] = []
    private var spaceObserver: NSObjectProtocol?
    private var refreshScheduled = false
    private var stopped = false
    private var pollingInterval: TimeInterval = 0
    private var pointerEvents = TendMenuBarPointerEvents()
    private var pointerMonitors: [Any] = []
    /// An install returned no monitor: poll as before for this run.
    private var monitorsUnavailable = false
    private var lastRendered: TendMenuBarRenderState?
    private var lastAccessibility: TendMenuBarAccessibilityState?
    private var usageRefreshAt = Date()
    private var screenSleeping = false
    private var sleepObservers: [NSObjectProtocol] = []

    /// Read-only AppKit surface for focused integration tests.
    var presentedCard: NSPopover? { popover }
    var presentationDiagnostics: String {
        "active=\(NSApp.isActive), anchor=\(String(describing: item.button?.window?.frame)), visible=\(String(describing: item.button?.window?.isVisible)), shown=\(popover?.isShown == true)"
    }

    private var geometry: TendMenuBarGeometry { TendMenuBarGeometry(count: chips.count) }

    init(model: AppModel) {
        self.model = model
        item = NSStatusBar.system.statusItem(withLength: TendMenuBarGeometry.markWidth)
        super.init()
        item.autosaveName = "Tend.AttentionCluster"
        if let button = item.button {
            button.target = self
            button.action = #selector(clicked)
            button.sendAction(on: [.leftMouseUp, .rightMouseUp])
            button.imagePosition = .imageOnly
            button.setAccessibilityElement(false)
            appearanceObservation = button.observe(\.effectiveAppearance, options: [.initial, .new]) { [weak self] _, _ in
                MainActor.assumeIsolated { self?.appearanceChanged() }
            }
        }
        // @Published fires before assignment. Defer the read until the model
        // and its attention center have both consumed the execution snapshot.
        model.$executionSnapshot.sink { [weak self] _ in self?.scheduleRefresh(force: false) }.store(in: &subscriptions)
        // Each of these is in the skip key, so an unchanged result skips.
        model.attention.$unreadPanes.sink { [weak self] _ in self?.scheduleRefresh(force: false) }.store(in: &subscriptions)
        model.$connectionState.sink { [weak self] _ in self?.scheduleRefresh(force: false) }.store(in: &subscriptions)
        observers.append(NotificationCenter.default.addObserver(forName: TendLimitCoverage.didChange, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.scheduleRefresh() }
        })
        registry.objectWillChange.sink { [weak self] _ in self?.scheduleRefresh(force: false) }.store(in: &subscriptions)
        if let aas = registry.module(AasModule.self) {
            aas.store.objectWillChange.sink { [weak self] _ in self?.scheduleRefresh(force: false) }.store(in: &subscriptions)
        }
        observers.append(NotificationCenter.default.addObserver(forName: UserDefaults.didChangeNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                let limit = TendPreferences.menuBarAgentLimit()
                let grouping = TendMenuBarGrouping(rawValue: UserDefaults.standard.string(forKey: TendPreferences.menuBarGroupingKey) ?? "") ?? .agent
                let aas = UserDefaults.standard.object(forKey: TendPreferences.menuBarAasChipKey) as? Bool ?? true
                let hostIcons = TendHostIcons.all()
                guard limit != self.configuredAgentLimit || grouping != self.grouping || aas != self.showAasChip
                        || hostIcons != self.hostIcons else { return }
                self.hostIcons = hostIcons
                self.configuredAgentLimit = limit
                self.grouping = grouping
                self.showAasChip = aas
                self.scheduleRefresh()
            }
        })
        observers.append(NotificationCenter.default.addObserver(forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.dismissForScreenChange() }
        })
        spaceObserver = NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.activeSpaceDidChangeNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.dismissForScreenChange() }
        }
        for (name, sleeping) in [(NSWorkspace.screensDidSleepNotification, true), (NSWorkspace.screensDidWakeNotification, false)] {
            sleepObservers.append(NSWorkspace.shared.notificationCenter.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self else { return }
                    self.screenSleeping = sleeping
                    self.lastPoint = nil
                    if sleeping { self.hidePeek() }
                    self.updatePollingRate()
                    self.setStatusTimer(!sleeping)
                    if !sleeping { self.refresh() }
                }
            })
        }
        refresh()
        setStatusTimer(true)
        updatePollingRate()
    }

    // The app delegate explicitly tears down AppKit resources on termination.
    func stop() {
        stopped = true
        timer?.invalidate()
        timer = nil
        setStatusTimer(false)
        setPointerMonitors(false)
        subscriptions.removeAll()
        appearanceObservation = nil
        hidePeek()
        popover?.close()
        if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
        keyMonitor = nil
        for observer in observers { NotificationCenter.default.removeObserver(observer) }
        observers.removeAll()
        if let spaceObserver { NSWorkspace.shared.notificationCenter.removeObserver(spaceObserver) }
        spaceObserver = nil
        for observer in sleepObservers { NSWorkspace.shared.notificationCenter.removeObserver(observer) }
        sleepObservers.removeAll()
        NSStatusBar.system.removeStatusItem(item)
    }

    private func scheduleRefresh(force: Bool = true) {
        if force { refreshForced = true }
        guard !stopped, !refreshScheduled else { return }
        refreshScheduled = true
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.refreshScheduled = false
            let forced = self.refreshForced
            self.refreshForced = false
            // A snapshot that changes nothing the folded cluster shows is
            // skipped; with the card, a peek or a hover open, everything is.
            if !forced, self.popover?.isShown != true, self.peek == nil, !self.pointerInside, self.focus == nil,
               self.currentInputs() == self.lastInputs {
                TendPerf.count("menubar.skipped")
                return
            }
            self.refresh()
        }
    }

    private func currentInputs() -> TendMenuBarInputs {
        let revision = model.executionRevision
        let agents: [TendMenuBarInputs.Agent]
        if let cached = inputAgents, cached.revision == revision {
            agents = cached.agents
        } else {
            agents = TendMenuBarInputs.agents(model.executionSnapshot.hostedAgents)
            inputAgents = (revision, agents)
        }
        return TendMenuBarInputs(agents: agents, unread: model.attention.unreadPanes,
                                 connection: model.connectionState, usage: usageChip())
    }

    /// The usage chip as `refresh` would draw it; nil while hidden.
    private func usageChip() -> TendMenuBarChip? {
        // No usage chip while the daemon's account module is off.
        let aas = showAasChip && registry.isEnabled("aas") && !model.swaps.accountModuleOff ? registry.module(AasModule.self) : nil
        return aas.flatMap { $0.availability.isAvailable ? TendMenuBarChip.aas($0.store) : nil }
    }

    private func refresh() {
        guard !stopped else { return }
        TendPerf.count("menubar.refresh")
        lastInputs = currentInputs()
        state.updateDraftAgents(model.executionSnapshot.hostedAgents, unread: model.attention.unreadPanes)
        candidates = order.update(model.executionSnapshot.hostedAgents, unread: model.attention.unreadPanes)
        let listed = TendMenuBarAgentOrder.popoverAgents(
            candidates, hosted: model.executionSnapshot.hostedAgents, unread: model.attention.unreadPanes)
        var content = listed
        if popover?.isShown == true {
            // Keep the reading/keyboard order stable while acknowledging cards.
            // Reviewed rows disappear together when the popover is dismissed.
            let live = Dictionary(uniqueKeysWithValues: model.executionSnapshot.hostedAgents.map { ($0.id, $0) })
            content = state.agents.compactMap { old in
                guard let hosted = live[old.id] else { return nil }
                let unread = TendAgentAttentionCenter.paneIdentity(for: hosted).map(model.attention.unreadPanes.contains) ?? false
                return TendMenuBarAgent(hosted: hosted, unread: unread)
            }
            let kept = Set(content.map(\.id))
            content.append(contentsOf: listed.filter { !kept.contains($0.id) })
        }
        if let selected = state.selectedID, !content.contains(where: { $0.id == selected }),
           let hosted = model.executionSnapshot.hostedAgents.first(where: { $0.id == selected }) {
            content.append(TendMenuBarAgent(hosted: hosted, unread: false))
        }
        if let scope = state.scope {
            let kept = Set(content.map(\.id))
            content.append(contentsOf: model.executionSnapshot.hostedAgents.compactMap { hosted in
                guard !kept.contains(hosted.id) else { return nil }
                let pane = TendAgentAttentionCenter.paneIdentity(for: hosted)
                let item = TendMenuBarAgent(hosted: hosted, unread: pane.map(model.attention.unreadPanes.contains) ?? false)
                return scope.contains(item) ? item : nil
            })
        }
        state.agents = content
        let activity = TendMenuBarChip.activity(candidates, grouping: grouping)
        let usage = lastInputs?.usage
        availableChips = activity + (usage.map { [$0] } ?? [])
        // Freeze membership, capsule width and overflow while pointing or reading.
        // Existing chips still receive live status; vanished sessions cannot act.
        if !pointerInside && focus == nil && popover?.isShown != true && animationStarted == nil {
            // Bound physical width rather than agent count. Leave most of the
            // menu bar to the active app and the user's other status items.
            let screen = item.button?.window?.screen ?? NSScreen.main
            let budget = min(320, (screen?.frame.width ?? 1440) * 0.2)
            let count = TendMenuBarGeometry.visibleAgentCount(total: activity.count, maximumWidth: budget - (usage == nil ? 0 : 26),
                maximumAgents: configuredAgentLimit)
            chips = Array(activity.prefix(count)) + (usage.map { [$0] } ?? [])
            overflow = max(0, activity.count - count)
            focus = nil
            pillWidthChips = chips
            positions = geometry.layout(focus: nil, pillWidth: TendMenuBarGeometry.disc)
            drawnPillWidth = TendMenuBarGeometry.disc
            lead = 0
            animationStarted = nil
            markOpacity = 1
        } else {
            chips = chips.map { old in
                if let current = availableChips.first(where: { $0.id == old.id }) { return current }
                if case .agent(let id) = old.destination, let item = content.first(where: { $0.id == id }) { return .agent(item) }
                return old
            }
        }
        render()
        updateAccessibility()
    }

    private func appearanceChanged() {
        let look = item.button?.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua])
        guard look != previousLook else { return }
        previousLook = look
        render() // Setting the image can fire KVO again: compare first.
    }

    private func setFocus(_ index: Int?) {
        guard index != focus else { return }
        hidePeek()
        focus = index
        focusSince = Date()
        animationFrom = positions
        animationMarkFrom = markOpacity
        animationPillFrom = index == nil ? drawnPillWidth : TendMenuBarGeometry.disc
        drawnPillWidth = animationPillFrom
        animationLeadFrom = lead
        animationStarted = Date()
        if NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
            animationStarted = nil
            positions = geometry.layout(focus: index, pillWidth: pillWidth)
            markOpacity = geometry.hidesMark(index) ? 0 : 1
            drawnPillWidth = index == nil ? TendMenuBarGeometry.disc : pillWidth
            lead = index == nil ? 0 : geometry.hoverLead(pillWidth: pillWidth)
            render()
            if index == nil && !pointerInside && popover?.isShown != true { refresh() }
        }
        updatePollingRate()
        updateAccessibility()
    }

    /// Every 15 s, on its own timer so a resting pointer needs no polling:
    /// caps and usage may expire without a new daemon snapshot.
    private func setStatusTimer(_ on: Bool) {
        statusTimer?.invalidate()
        statusTimer = nil
        guard on, !stopped else { return }
        let timer = Timer(timeInterval: TendMenuBarPolling.statusRefresh, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.statusTick() }
        }
        timer.tolerance = 1
        RunLoop.main.add(timer, forMode: .common)
        statusTimer = timer
    }

    private func statusTick() {
        guard !stopped, !screenSleeping else { return }
        statusRefreshAt = Date()
        refresh()
        if showAasChip, registry.isEnabled("aas"), !model.swaps.accountModuleOff,
           let aas = registry.module(AasModule.self), aas.availability.isAvailable,
           !aas.store.isRefreshing,
           TendMenuBarPolling.refreshUsage(chipShown: true, lastAttempt: usageRefreshAt, lastSuccess: aas.store.lastRefreshedAt, now: statusRefreshAt) {
            usageRefreshAt = statusRefreshAt
            Task { await aas.store.refresh() }
        }
        // A pointer warped while resting sent no event: look once. A move
        // found here was missed by the monitors, which suspends resting.
        if resting { tick(fromTimer: true) }
    }

    private func tick(fromTimer: Bool = false) {
        TendPerf.count(fromTimer ? "menubar.tick" : "menubar.tick.event")
        let now = Date()
        let point = NSEvent.mouseLocation
        if point != lastPoint {
            if fromTimer, lastPoint != nil {
                pointerEvents.timerSawMove(at: ProcessInfo.processInfo.systemUptime)
                // Events missed a move: keep polling for a while.
                if pointerEvents.missed { lastMissAt = ProcessInfo.processInfo.systemUptime }
            }
            if lastPoint != nil { lastMoveAt = ProcessInfo.processInfo.systemUptime }
            lastPoint = point
            let wasInside = pointerInside
            let wasOnChip = pointerOnChip
            pointerOnChip = false
            if (focus != nil || pointerInside || isNearMenuBar(point)), let frame = itemFrame(near: point) {
                switch TendMenuBarHoverPolicy.zone(point: point, item: frame, peek: peek?.frame) {
                case .item:
                    pointerInside = true
                    if let index = chipIndex(near: point, frame: frame) {
                        pointerOnChip = true
                        foldIntent.cancel()
                        if !wasOnChip { focusSince = now }
                        setFocus(index) // No dwell delay before unfolding.
                    } else {
                        scheduleFold(grace: TendMenuBarHoverPolicy.exitGrace, now: now)
                    }
                case .margin:
                    pointerInside = focus != nil
                    foldIntent.cancel()
                case .peek:
                    pointerInside = false
                    scheduleFold(grace: TendMenuBarHoverPolicy.peekGrace, now: now)
                case .outside:
                    pointerInside = false
                    scheduleFold(grace: TendMenuBarHoverPolicy.exitGrace, now: now)
                }
            } else {
                pointerInside = false
                scheduleFold(grace: TendMenuBarHoverPolicy.exitGrace, now: now)
            }
            if wasInside && !pointerInside && focus == nil && animationStarted == nil && popover?.isShown != true { refresh() }
        }
        if popover?.isShown != true, foldIntent.consume(now: now) { setFocus(nil) }
        if let start = animationStarted {
            let t = min(1, Date().timeIntervalSince(start) / (focus == nil ? TendMenuBarHoverPolicy.foldDuration : TendMenuBarHoverPolicy.unfoldDuration))
            let ease = CGFloat(1 - pow(1 - t, 3))
            let targets = geometry.layout(focus: focus, pillWidth: pillWidth)
            positions = chips.indices.map { index in
                let target = targets[index]
                let from = animationFrom.indices.contains(index) ? animationFrom[index] : target
                return from + (target - from) * ease
            }
            let target: CGFloat = geometry.hidesMark(focus) ? 0 : 1
            markOpacity = animationMarkFrom + (target - animationMarkFrom) * ease
            let pillTarget = focus == nil ? TendMenuBarGeometry.disc : pillWidth
            drawnPillWidth = animationPillFrom + (pillTarget - animationPillFrom) * ease
            let leadTarget = focus == nil ? 0 : geometry.hoverLead(pillWidth: pillWidth)
            lead = (animationLeadFrom + (leadTarget - animationLeadFrom) * ease).rounded()
            if t >= 1 {
                animationStarted = nil
                if focus == nil && !pointerInside && popover?.isShown != true { refresh() }
            }
            render()
        }
        if pointerOnChip, popover?.isShown != true, peek == nil,
           let focus, Date().timeIntervalSince(focusSince) >= 0.3 {
            showPeek(focus)
        }
        updatePollingRate()
    }

    private func scheduleFold(grace: TimeInterval, now: Date = .now) {
        guard focus != nil, popover?.isShown != true else { return }
        foldIntent.schedule(now: now, grace: grace)
    }

    private func updatePollingRate() {
        guard !stopped else { return }
        if screenSleeping {
            timer?.invalidate()
            timer = nil
            pollingInterval = 0
            resting = false
            setPointerMonitors(false)
            return
        }
        let busy = animationStarted != nil || foldIntent.deadline != nil || pointerInside || focus != nil
            || peek != nil || popover?.isShown == true
        if !monitorsUnavailable,
           TendMenuBarPolling.rests(busy: busy, sinceMove: ProcessInfo.processInfo.systemUptime - lastMoveAt,
                                    sinceMiss: ProcessInfo.processInfo.systemUptime - lastMissAt) {
            // Nothing moves and nothing animates: the next mouse-moved
            // event, not a timer, wakes the hover check.
            setPointerMonitors(true)
            if pointerEvents.installed {
                if !resting { TendPerf.count("menubar.rest") }
                resting = true
                timer?.invalidate()
                timer = nil
                pollingInterval = 0
                return
            }
        }
        resting = false
        let distance = focus == nil && peek == nil ? distanceToMenuBar(lastPoint ?? NSEvent.mouseLocation) : 0
        setPointerMonitors(distance < TendMenuBarPolling.eventDrivenDistance)
        let interval = TendMenuBarPolling.interval(pointerInside: pointerInside, animating: animationStarted != nil, popoverShown: popover?.isShown == true, waitingToFold: foldIntent.deadline != nil,
            distanceToMenuBar: distance, pointerEvents: pointerEvents.drivesHover)
        guard interval != pollingInterval else { return }
        pollingInterval = interval
        timer?.invalidate()
        let timer = Timer(timeInterval: interval, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick(fromTimer: true) }
        }
        timer.tolerance = interval / 4
        RunLoop.main.add(timer, forMode: .common)
        self.timer = timer
    }

    /// Mouse-moved monitors exist only near a menu bar: far from one, an
    /// event for every move would cost more than the slow timer.
    private func setPointerMonitors(_ on: Bool) {
        guard on != pointerEvents.installed, !(on && monitorsUnavailable) else { return }
        if on {
            let mask: NSEvent.EventTypeMask = [.mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged]
            // Global monitors see moves over other apps (and the menu bar);
            // the local one, moves over Tend's own windows.
            let global = NSEvent.addGlobalMonitorForEvents(matching: mask) { [weak self] _ in
                MainActor.assumeIsolated { self?.pointerMoved() }
            }
            let local = NSEvent.addLocalMonitorForEvents(matching: mask) { [weak self] event in
                MainActor.assumeIsolated { self?.pointerMoved() }
                return event
            }
            pointerMonitors = [global, local].compactMap { $0 }
            // Each half covers moves the other cannot see; without both,
            // keep polling.
            if pointerMonitors.count == 2 {
                pointerEvents.install()
            } else {
                pointerMonitors.forEach(NSEvent.removeMonitor)
                pointerMonitors.removeAll()
                pointerEvents.uninstall()
                monitorsUnavailable = true
            }
        } else {
            pointerMonitors.forEach(NSEvent.removeMonitor)
            pointerMonitors.removeAll()
            pointerEvents.uninstall()
        }
    }

    private func pointerMoved() {
        guard !stopped, !screenSleeping, pointerEvents.installed else { return }
        if resting {
            // The pointer woke up: check it now, then poll or follow events
            // for its distance as usual.
            resting = false
            lastMoveAt = ProcessInfo.processInfo.systemUptime
            tick()
            return
        }
        let restored = !pointerEvents.drivesHover
        let now = ProcessInfo.processInfo.systemUptime
        switch pointerEvents.received(at: now, timerTracking: pollingInterval <= 1.0 / 60) {
        case .now:
            tick()
        case .after(let wait, let generation):
            DispatchQueue.main.asyncAfter(deadline: .now() + wait) { [weak self] in
                guard let self, !self.stopped,
                      self.pointerEvents.trailingCheck(at: ProcessInfo.processInfo.systemUptime, generation: generation) else { return }
                self.tick()
            }
        case .none:
            // Events are back: let the timer slow down again.
            if restored { updatePollingRate() }
        }
    }

    /// Most pointer movement is nowhere near a menu bar. Avoid asking AppKit
    /// for the replicated status window's frame on those idle movements.
    private func isNearMenuBar(_ point: NSPoint) -> Bool {
        currentMenuBarBands.contains { $0.contains(point) }
    }

    private var currentMenuBarBands: [NSRect] {
        let bands = menuBarBands ?? NSScreen.screens.map { screen in
            let height = max(screen.frame.maxY - screen.visibleFrame.maxY, NSStatusBar.system.thickness, 40) + 12
            return NSRect(x: screen.frame.minX, y: screen.frame.maxY - height,
                          width: screen.frame.width, height: height + 1)
        }
        menuBarBands = bands
        return bands
    }

    /// How far the pointer is from the nearest menu bar band, in points.
    private func distanceToMenuBar(_ point: NSPoint) -> CGFloat {
        TendMenuBarPolling.distance(from: point, to: currentMenuBarBands)
    }

    /// Translate the offscreen stand-in to the pointer's display, retaining
    /// the distance from that display's right edge (BarShelf's replicant fix).
    private func itemFrame(near point: NSPoint) -> NSRect? {
        guard let button = item.button, let window = button.window,
              let home = window.screen ?? NSScreen.main,
              let screen = NSScreen.screens.first(where: { NSMouseInRect(point, $0.frame, false) }) else { return nil }
        let rect = window.convertToScreen(button.convert(button.bounds, to: nil))
        let fromRight = home.frame.maxX - rect.minX
        let height = max(screen.frame.maxY - screen.visibleFrame.maxY, NSStatusBar.system.thickness)
        return NSRect(x: screen.frame.maxX - fromRight, y: screen.frame.maxY - height, width: rect.width, height: height)
    }

    @objc private func clicked() {
        foldIntent.cancel()
        let point = NSEvent.mouseLocation
        if NSApp.currentEvent?.type != .rightMouseUp,
           let frame = itemFrame(near: point),
           let index = chipIndex(near: point, frame: frame), chips.indices.contains(index) {
            showChip(chips[index])
        } else {
            showOverview()
        }
    }

    func showOverview() {
        guard !toggleCard(destination: nil) else { return }
        state.scope = nil
        state.showingUsage = false
        selectedChipID = nil
        cardDestination = nil
        show(selected: nil)
    }

    private func toggleCard(destination: String?) -> Bool {
        let closing = closingClick
        closingClick = nil
        let action = TendMenuBarCardInteraction.action(
            requested: destination, current: cardDestination, shown: popover?.isShown == true,
            closed: closing?.destination, closedAt: closing?.at, now: .now)
        switch action {
        case .close: popover?.performClose(nil); return true
        case .ignore: return true
        case .open: return false
        }
    }

    private func showAgent(_ id: String) {
        guard state.displayedAgents.contains(where: { $0.id == id }) else { show(selected: nil); return }
        show(selected: id)
    }

    func showChip(_ chip: TendMenuBarChip) {
        guard !toggleCard(destination: chip.id) else { return }
        selectedChipID = chip.id
        cardDestination = chip.id
        switch chip.destination {
        case .agent(let id):
            state.scope = nil
            state.showingUsage = false
            showAgent(id)
        case .group(let scope):
            state.scope = scope
            state.showingUsage = false
            refresh()
            show(selected: nil)
        case .aas:
            guard registry.isEnabled("aas"), !model.swaps.accountModuleOff else { return }
            state.scope = nil
            state.showingUsage = true
            show(selected: nil)
        }
    }

    private func show(selected: String?) {
        foldIntent.cancel()
        hidePeek()
        if popover?.isShown == true {
            state.selectedID = selected
            acknowledge(selected)
            setFocus(chips.firstIndex { $0.id == selectedChipID })
            NSApp.activate(ignoringOtherApps: true)
            popover?.contentViewController?.view.window?.makeKey()
            render()
            return
        }
        state.selectedID = selected
        guard let button = item.button else { return }
        let surface = NSPopover()
        surface.behavior = .transient
        surface.animates = false
        surface.delegate = self
        let hosting = NSHostingController(rootView: TendMenuBarContent(
            model: model, state: state, attention: model.attention,
            dismiss: { [weak self] in self?.popover?.performClose(nil) },
            select: { [weak self] id in self?.selectInCard(id) },
            selectScope: { [weak self] scope in self?.selectScope(scope) }
        ))
        hosting.sizingOptions = [.preferredContentSize]
        surface.contentViewController = hosting
        popover = surface
        let index = chips.firstIndex { $0.id == selectedChipID }
        if let index { setFocus(index) }
        NSApp.activate(ignoringOtherApps: true)
        surface.show(relativeTo: index.map(chipRect) ?? markRect, of: button, preferredEdge: .minY)
        if surface.isShown { acknowledge(selected) }
        surface.contentViewController?.view.window?.makeKey()
        installKeyMonitor()
        render()
    }

    func selectInCard(_ id: String?) {
        state.selectedID = id
        acknowledge(id)
        state.showingUsage = false
        let index = id.flatMap { id in chips.firstIndex(where: { $0.memberIDs.contains(id) }) }
        selectedChipID = index.map { chips[$0].id }
        setFocus(index)
        refresh()
    }

    private func selectScope(_ scope: TendMenuBarScope) {
        state.scope = scope
        state.selectedID = nil
        state.showingUsage = false
        selectedChipID = scope.key
        setFocus(chips.firstIndex { $0.id == scope.key })
        refresh()
    }

    /// Opening a named card counts as viewing that session; hovering does not.
    /// Membership stays frozen until the card/pointer leave, avoiding jumps.
    private func acknowledge(_ id: String?) {
        guard let id, let agent = state.displayedAgents.first(where: { $0.id == id }),
              let pane = agent.pane else { return }
        model.attention.markRead(pane, agentSessionID: agent.hosted.agent.agentSessionID)
    }

    func popoverDidClose(_ notification: Notification) {
        if NSApp.currentEvent?.type == .leftMouseDown || NSApp.currentEvent?.type == .rightMouseDown { closingClick = (cardDestination, Date()) }
        if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
        keyMonitor = nil
        popover?.contentViewController = nil
        popover = nil
        state.selectedID = nil
        state.scope = nil
        state.showingUsage = false
        selectedChipID = nil
        cardDestination = nil
        if !pointerInside { scheduleFold(grace: TendMenuBarHoverPolicy.exitGrace) }
        if animationStarted == nil { refresh() } else { render() }
        // Closing can start the fold grace or hover tracking: rearm at once
        // rather than on the next slow check.
        updatePollingRate()
    }

    private func installKeyMonitor() {
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let consumed = MainActor.assumeIsolated {
                guard let self, event.window == self.popover?.contentViewController?.view.window,
                      !(event.window?.firstResponder is NSTextView),
                      event.modifierFlags.intersection([.command, .control, .option, .shift]).isEmpty,
                      !self.state.showingUsage,
                      [123, 124].contains(event.keyCode), !self.state.visibleAgents.isEmpty else { return false }
                let current = self.state.visibleAgents.firstIndex { $0.id == self.state.selectedID }
                let next = current.map { $0 + (event.keyCode == 123 ? -1 : 1) } ?? 0
                if self.state.visibleAgents.indices.contains(next) { self.selectInCard(self.state.visibleAgents[next].id) }
                return true
            }
            return consumed ? nil : event
        }
    }

    private func showPeek(_ index: Int) {
        guard chips.indices.contains(index), let frame = itemFrame(near: NSEvent.mouseLocation) else { return }
        let agent = chips[index]
        let panel = NSPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: true)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.ignoresMouseEvents = true
        panel.level = .popUpMenu
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        let view = NSHostingView(rootView: TendMenuBarChipPeek(item: agent))
        let size = view.fittingSize
        let screen = NSScreen.screens.first { NSMouseInRect(NSEvent.mouseLocation, $0.frame, false) }
        let center = frame.minX + chipRect(index).midX
        let x = min(max(center - size.width / 2, screen?.frame.minX ?? 0), (screen?.frame.maxX ?? center + size.width) - size.width)
        panel.contentView = view
        panel.setFrame(NSRect(x: x, y: frame.minY - size.height - 5, width: size.width, height: size.height), display: true)
        panel.orderFrontRegardless()
        peek = panel
    }

    private func hidePeek() {
        peek?.orderOut(nil)
        peek?.contentView = nil
        peek = nil
    }

    private func dismissForScreenChange() {
        menuBarBands = nil
        foldIntent.cancel()
        setFocus(nil)
        hidePeek()
        popover?.close()
        pointerInside = false
        lastPoint = nil
        refresh()
        updatePollingRate()
    }

    /// Stack origin inside the real button, including its system-added
    /// padding and the animated extension. Use this for every hit and anchor.
    private var clusterOrigin: CGFloat {
        guard let button = item.button, let image = button.image else { return lead }
        return TendMenuBarGeometry.origin(buttonWidth: button.bounds.width, imageWidth: image.size.width, lead: lead)
    }

    private func chipIndex(near point: NSPoint, frame: NSRect) -> Int? {
        let imageHeight = item.button?.image?.size.height ?? 24
        let imagePoint = CGPoint(x: point.x - frame.minX - clusterOrigin,
            y: point.y - frame.minY - (frame.height - imageHeight) / 2)
        return TendMenuBarPaintGeometry(count: chips.count, positions: positions, focus: focus, pillWidth: drawnPillWidth,
            badged: Set(chips.indices.filter { chips[$0].status.needsAttention || chips[$0].unread })).index(at: imagePoint)
    }

    private func chipRect(_ index: Int) -> NSRect {
        // Folded, no capsule is open and its width is not needed.
        let pill = focus == nil ? TendMenuBarGeometry.disc : pillWidth
        let xs = geometry.layout(focus: focus, pillWidth: pill)
        let x = xs.indices.contains(index) ? xs[index] : 0
        let width = index == focus ? max(TendMenuBarGeometry.slot, pill + 2 * TendMenuBarGeometry.inset) : TendMenuBarGeometry.slot
        return NSRect(x: clusterOrigin + x, y: 0, width: width, height: item.button?.bounds.height ?? 24)
    }

    private var markRect: NSRect {
        NSRect(x: clusterOrigin + geometry.markX, y: 0, width: TendMenuBarGeometry.markWidth, height: item.button?.bounds.height ?? 24)
    }

    private func render() {
        guard !stopped, !screenSleeping, let button = item.button else { return }
        // Brand rule A: each room of the mark lights for one kind of state
        // anywhere in the fleet, not only among the chips shown.
        let mark: TendBrandMark
        switch model.connectionState {
        case .failed, .upgradeRequired: mark = .quiet
        case .connecting, .connected: mark = TendBrandMark(statuses: model.executionSnapshot.hostedAgents.map(\.agent.status))
        }
        let liveAgents = Set(state.agents.map(\.id))
        let liveIDs = Set(availableChips.map(\.id)).union(chips.filter { !$0.memberIDs.isDisjoint(with: liveAgents) }.map(\.id))
        let current = TendMenuBarRenderState(chips: chips, positions: positions, focus: focus, pillWidth: drawnPillWidth,
            lead: lead, markOpacity: markOpacity, overflow: overflow, selectedID: selectedChipID,
            liveIDs: liveIDs, dark: previousLook == .darkAqua, mark: mark,
            backingScales: TendMenuBarAgentRenderer.backingScales)
        guard current != lastRendered else { return }
        lastRendered = current
        let image = TendMenuBarAgentRenderer.image(
            chips: chips, positions: positions, focus: focus, pillWidth: drawnPillWidth,
            lead: lead, markOpacity: markOpacity, overflow: overflow, selectedID: selectedChipID,
            liveIDs: liveIDs, dark: previousLook == .darkAqua, mark: mark, scales: current.backingScales
        )
        item.length = image.size.width
        button.image = image
        updateAccessibility()
        if popover?.isShown == true {
            let selected = chips.firstIndex { $0.id == selectedChipID }
            popover?.positioningRect = selected.map(chipRect) ?? markRect
        }
    }

    private func updateAccessibility() {
        guard let button = item.button else { return }
        let labels = chips.map { "\($0.name), \($0.location), \($0.menuStatusLabel)" }
        let rects = chips.indices.map(chipRect) + [markRect]
        let current = TendMenuBarAccessibilityState(ids: chips.map(\.id), labels: labels, rects: rects, overflow: overflow)
        guard current != lastAccessibility else { return }
        lastAccessibility = current
        var elements: [NSAccessibilityElement] = []
        for (index, agent) in chips.enumerated() {
            let element = TendMenuBarElement(label: "\(agent.name), \(agent.location), \(agent.menuStatusLabel)", parent: button,
                rect: chipRect(index)) { [weak self] in self?.showChip(agent) }
            elements.append(element)
        }
        elements.append(TendMenuBarElement(label: "Tend", parent: button, rect: markRect) { [weak self] in self?.showOverview() })
        if overflow > 0 {
            elements.append(TendMenuBarElement(label: String(localized: "\(overflow) more items"), parent: button,
                rect: NSRect(x: clusterOrigin + geometry.width, y: 0, width: TendMenuBarGeometry.overflowWidth, height: 24)) { [weak self] in self?.showOverview() })
        }
        button.setAccessibilityChildren(elements)
        button.toolTip = nil // The hover panel follows the individual chip.
    }
}

@MainActor
private final class TendMenuBarElement: NSAccessibilityElement {
    private nonisolated let press: @MainActor @Sendable () -> Void
    init(label: String, parent: NSView, rect: NSRect, press: @escaping @MainActor @Sendable () -> Void) {
        self.press = press
        super.init()
        setAccessibilityRole(.button)
        setAccessibilityLabel(label)
        setAccessibilityParent(parent)
        setAccessibilityFrameInParentSpace(rect)
    }
    nonisolated override func accessibilityPerformPress() -> Bool {
        let action = press
        return MainActor.assumeIsolated { action(); return true }
    }
}
