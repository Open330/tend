// What makes the blobs feel alive: they squish when tapped, stretch and
// spring back when dragged, look where you look, and "type" while a helper
// works on your message. Plus the soft moving backdrop behind the chat.
import SwiftUI

/// A blob you can poke. Tap: a jelly squish, a happy face for a moment and
/// a soft haptic, then `onTap`. Drag (when `draggable`): it follows with a
/// rubber band, its eyes follow your finger, and it springs back.
struct InteractiveBlob: View {
    var look: BlobLook
    var mood: BlobMood
    var size: CGFloat
    var phase: Double = 0
    var gaze: CGSize = .zero
    var draggable = false
    /// Bump to make it hop once (a message was sent, an answer arrived).
    var hop: Int = 0
    var live = true
    var onTap: () -> Void = {}

    @State private var drag: CGSize = .zero
    @State private var squish = false
    @State private var delighted = false
    @State private var taps = 0
    @State private var hopping = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        TendBlob(look: look, mood: delighted ? .done : mood, size: size, phase: phase, gaze: currentGaze, live: live || drag != .zero)
            .scaleEffect(x: scaleX, y: scaleY, anchor: .bottom)
            .offset(x: band(drag.width), y: band(drag.height) - (hopping ? size * 0.22 : 0))
            .contentShape(Circle())
            .gesture(draggable ? dragGesture : nil)
            .onTapGesture { poke() }
            .tendFeedback(.impact(flexibility: .soft, intensity: 0.7), trigger: taps)
            .onChange(of: hop) { _, _ in jump() }
            .accessibilityAddTraits(.isButton)
    }

    private var currentGaze: CGSize {
        if drag != .zero {
            return CGSize(width: max(-1, min(1, drag.width / 60)), height: max(-1, min(1, drag.height / 60)))
        }
        return gaze
    }

    /// Stretches along the drag, squashes when poked.
    private var scaleX: CGFloat {
        if squish { return 1.2 }
        let pull = min(abs(drag.width), 120) / 120
        let push = min(abs(drag.height), 120) / 120
        return 1 + pull * 0.14 - push * 0.06
    }

    private var scaleY: CGFloat {
        if squish { return 0.8 }
        let pull = min(abs(drag.height), 120) / 120
        let push = min(abs(drag.width), 120) / 120
        return 1 + pull * 0.14 - push * 0.06
    }

    /// Diminishing movement: the further you pull, the harder it resists.
    private func band(_ value: CGFloat) -> CGFloat {
        let limit = size * 1.4
        return limit * (1 - 1 / (abs(value) / limit + 1)) * (value < 0 ? -1 : 1)
    }

    private var dragGesture: some Gesture {
        DragGesture(minimumDistance: 3)
            .onChanged { value in
                withAnimation(.interactiveSpring(response: 0.25, dampingFraction: 0.8)) { drag = value.translation }
            }
            .onEnded { _ in
                withAnimation(.spring(response: 0.55, dampingFraction: 0.38)) { drag = .zero }
                taps += 1
            }
    }

    private func poke() {
        taps += 1
        onTap()
        guard !reduceMotion else { return }
        withAnimation(.spring(response: 0.16, dampingFraction: 0.55)) { squish = true }
        delighted = true
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(120))
            withAnimation(.spring(response: 0.5, dampingFraction: 0.32)) { squish = false }
            try? await Task.sleep(for: .milliseconds(800))
            delighted = false
        }
    }

    private func jump() {
        guard !reduceMotion else { return }
        withAnimation(.spring(response: 0.22, dampingFraction: 0.6)) { hopping = true }
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(180))
            withAnimation(.spring(response: 0.45, dampingFraction: 0.42)) { hopping = false }
        }
    }
}

/// Three little blobs bouncing in a bubble: a helper is on it.
struct TypingBubble: View {
    var look: BlobLook
    @State private var visible = true
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        TimelineView(.animation(minimumInterval: 1 / 30, paused: reduceMotion || !visible)) { context in
            let time = context.date.timeIntervalSinceReferenceDate
            HStack(spacing: 5) {
                ForEach(0..<3, id: \.self) { index in
                    let wave = sin(time * 6 - Double(index) * 0.9)
                    Circle()
                        .fill(Theme.tint(look).opacity(0.55 + 0.45 * max(0, wave)))
                        .frame(width: 8, height: 8)
                        .scaleEffect(1 + 0.25 * max(0, wave))
                        .offset(y: -4 * max(0, wave))
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
            .background(Theme.bubble, in: BubbleShape(mine: false))
        }
        .onGeometryChange(for: Bool.self) { proxy in
            // A room can stay laid out while outside the pager's viewport.
            // Check the outer pager as well as the room's own scroll view.
            [Axis.horizontal, .vertical].allSatisfy { axis in
                let space = NamedCoordinateSpace.scrollView(axis: axis)
                guard let bounds = proxy.bounds(of: space) else { return true }
                return proxy.frame(in: space).intersects(CGRect(origin: .zero, size: bounds.size))
            }
        } action: { visible = $0 }
        .accessibilityLabel("Working on it")
    }
}
