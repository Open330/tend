// The Mac's pager: the room in front and its neighbours side by side, moved
// by a two-finger swipe on the trackpad. Placed by arithmetic (page index ×
// width, plus the swipe so far), not by a scroll view's offset: a paging
// scroll view beside a sidebar, under a clear title bar, kept stopping
// between rooms whenever the window laid out again.
#if os(macOS)
import AppKit
import SwiftUI

struct SlidePager<Page: View>: View {
    let pages: [String]
    let current: String
    let width: CGFloat
    @ViewBuilder let page: (String) -> Page
    /// A swipe came to rest on this room.
    let swiped: (String) -> Void
    @State private var drag: CGFloat = 0
    @State private var settling = false
    /// Bumped when the room in front or the pages change from outside (a
    /// pick in the list, a room gone): a swipe still settling then lands
    /// nowhere.
    @State private var generation = 0
    /// Bumped by the same: the trackpad gesture under way is dropped until
    /// the next one begins.
    @State private var dropped = 0

    private var index: Int { pages.firstIndex(of: current) ?? 0 }
    private var moving: Bool { drag != 0 || settling }

    var body: some View {
        HStack(spacing: 0) {
            ForEach(pages, id: \.self) { room in
                // Only the room in front is built until a swipe starts:
                // rooms beside it would redraw on every poll and animate
                // their typing bubbles unseen.
                if room == current || moving {
                    page(room).frame(width: width)
                } else {
                    Theme.paper.frame(width: width)
                }
            }
        }
        .frame(width: width, alignment: .leading)
        .offset(x: -CGFloat(index) * width + drag)
        .frame(width: width, alignment: .leading)
        .clipped()
        .background(TrackpadSwipe(enabled: pages.count > 1 && !settling, dropped: dropped, changed: changed, ended: ended))
        .onChange(of: current) { _, _ in reset() }
        .onChange(of: pages) { _, _ in reset() }
        .accessibilityAction(named: Text("Next Room")) { go(by: 1) }
        .accessibilityAction(named: Text("Previous Room")) { go(by: -1) }
    }

    private func changed(_ dx: CGFloat) {
        let next = drag + dx
        // Past the first or last room it gives a little, then holds.
        let beyond = (next > 0 && index == 0) || (next < 0 && index == pages.count - 1)
        drag = beyond ? drag + dx * 0.25 : next
    }

    /// The swipe let go (or was cancelled: back to where it began).
    private func ended(_ velocity: CGFloat, cancelled: Bool) {
        let target = cancelled ? index : Self.target(from: index, of: pages.count, drag: drag, velocity: velocity, width: width)
        settle(on: target)
    }

    /// The pager's room or pages changed under a swipe: drop it.
    private func reset() {
        dropped += 1
        guard drag != 0 || settling else { return }
        generation += 1
        var quiet = Transaction()
        quiet.disablesAnimations = true
        withTransaction(quiet) { drag = 0 }
        settling = false
    }

    /// Where a swipe lets go: the next room once it is pulled a fifth of
    /// the way or flicked, else back; never past the first or last.
    nonisolated static func target(from index: Int, of count: Int, drag: CGFloat, velocity: CGFloat, width: CGFloat) -> Int {
        let far = width * 0.22
        if drag < -far || velocity < -500 { return min(index + 1, count - 1) }
        if drag > far || velocity > 500 { return max(index - 1, 0) }
        return index
    }

    private func go(by step: Int) {
        let target = index + step
        guard pages.indices.contains(target), !settling else { return }
        settle(on: target)
    }

    private func settle(on target: Int) {
        let from = index
        let room = pages[target]
        settling = true
        generation += 1
        let mine = generation
        withAnimation(.spring(response: 0.3, dampingFraction: 0.92)) {
            drag = CGFloat(from - target) * width
        } completion: {
            // Something else moved the pager meanwhile: that wins.
            guard generation == mine else { return }
            // The pager is laid out again around the room it came to: the
            // same picture, so no animation.
            var quiet = Transaction()
            quiet.disablesAnimations = true
            withTransaction(quiet) {
                drag = 0
                if target != from { swiped(room) }
            }
            if target != from { ChatPerformanceBench.count("SlidePager.moved") }
            settling = false
        }
    }
}

/// Two-finger horizontal swipes over this view's area of the window. A
/// gesture is the pager's once it goes more sideways than up or down;
/// until then, and for vertical ones, events go on to the room below.
private struct TrackpadSwipe: NSViewRepresentable {
    var enabled: Bool
    var dropped: Int
    var changed: (CGFloat) -> Void
    var ended: (CGFloat, Bool) -> Void

    func makeNSView(context: Context) -> Catcher { Catcher() }

    func updateNSView(_ view: Catcher, context: Context) {
        view.enabled = enabled
        if view.dropped != dropped {
            view.dropped = dropped
            view.drop()
        }
        view.changed = changed
        view.ended = ended
    }

    static func dismantleNSView(_ view: Catcher, coordinator: ()) { view.stop() }

    final class Catcher: NSView {
        var enabled = true
        var dropped = 0
        var changed: (CGFloat) -> Void = { _ in }
        var ended: (CGFloat, Bool) -> Void = { _, _ in }
        private var monitor: Any?
        private enum Axis { case none, deciding, sideways, other }
        private var axis = Axis.none
        private var pending = CGSize.zero
        private var velocity: CGFloat = 0
        private var last: TimeInterval = 0
        /// The glide after a sideways swipe is the pager's too.
        private var gliding = false

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            stop()
            if window != nil {
                monitor = NSEvent.addLocalMonitorForEvents(matching: .scrollWheel) { [weak self] event in
                    self?.handle(event) ?? event
                }
            }
        }

        // Never in the way of clicks.
        override func hitTest(_ point: NSPoint) -> NSView? { nil }

        /// The rest of a gesture still under a finger goes on to the room
        /// below (a glide after one already let go stays swallowed).
        func drop() {
            if axis != .none { axis = .other }
        }

        func stop() {
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
        }

        private func handle(_ event: NSEvent) -> NSEvent? {
            let ours = event.window === window || (event.window == nil && ChatPerformanceBench.running)
            guard ours, event.hasPreciseScrollingDeltas else { return event }
            if !event.momentumPhase.isEmpty {
                guard gliding else { return event }
                if event.momentumPhase.contains(.ended) || event.momentumPhase.contains(.cancelled) { gliding = false }
                return nil
            }
            if event.phase.contains(.began) {
                gliding = false
                let point = convert(event.locationInWindow, from: nil)
                guard enabled, bounds.contains(point) else {
                    axis = .other
                    return event
                }
                axis = .deciding
                pending = .zero
                velocity = 0
                last = event.timestamp
            }
            if event.phase.contains(.ended) || event.phase.contains(.cancelled) {
                defer { axis = .none }
                if axis == .sideways {
                    gliding = true
                    let cancelled = event.phase.contains(.cancelled)
                    ended(cancelled ? 0 : velocity, cancelled)
                }
                return event
            }
            guard event.phase.contains(.changed) || event.phase.contains(.began) else { return event }
            let dx = event.scrollingDeltaX
            let dy = event.scrollingDeltaY
            switch axis {
            case .deciding:
                pending.width += dx
                pending.height += dy
                guard abs(pending.width) + abs(pending.height) > 6 else { return event }
                if abs(pending.width) > abs(pending.height) * 1.2 {
                    axis = .sideways
                    track(pending.width, at: event.timestamp)
                    return nil
                }
                axis = .other
                return event
            case .sideways:
                track(dx, at: event.timestamp)
                return nil
            case .none, .other:
                return event
            }
        }

        private func track(_ dx: CGFloat, at time: TimeInterval) {
            let elapsed = max(time - last, 1.0 / 240)
            velocity = velocity * 0.4 + (dx / elapsed) * 0.6
            last = time
            changed(dx)
        }
    }
}
#endif
