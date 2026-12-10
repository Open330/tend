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
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        TimelineView(.animation(minimumInterval: 1 / 30, paused: reduceMotion)) { context in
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
        .accessibilityLabel("Working on it")
    }
}

/// A slow pastel wash that drifts behind the chat. Barely there: it gives
/// the screen life without pulling the eye from the conversation.
struct AuroraBackground: View {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.calmMotion) private var calm

    var body: some View {
        TimelineView(.animation(minimumInterval: 1 / 10, paused: reduceMotion || calm)) { context in
            let t = reduceMotion || calm ? 0 : context.date.timeIntervalSinceReferenceDate
            Group {
                if #available(iOS 18.0, macOS 15.0, *) {
                    MeshGradient(width: 3, height: 3, points: points(t), colors: colors)
                } else {
                    LinearGradient(colors: [colors[0], colors[4], colors[8]], startPoint: .topLeading, endPoint: .bottomTrailing)
                }
            }
        }
        .ignoresSafeArea()
    }

    private func points(_ t: Double) -> [SIMD2<Float>] {
        func wobble(_ base: SIMD2<Float>, _ speed: Double, _ seed: Double) -> SIMD2<Float> {
            SIMD2(base.x + Float(sin(t * speed + seed) * 0.12), base.y + Float(cos(t * speed * 0.8 + seed) * 0.12))
        }
        return [
            [0, 0], [0.5, 0], [1, 0],
            [0, 0.5], wobble([0.5, 0.5], 0.23, 1.1), [1, 0.5],
            [0, 1], [0.5, 1], [1, 1],
        ].enumerated().map { index, point in
            // Edges stay put along their edge; the middle and edge midpoints drift.
            switch index {
            case 1: SIMD2(0.5 + Float(sin(t * 0.17) * 0.15), 0)
            case 3: SIMD2(0, 0.5 + Float(cos(t * 0.19) * 0.15))
            case 5: SIMD2(1, 0.5 + Float(sin(t * 0.21 + 2) * 0.15))
            case 7: SIMD2(0.5 + Float(cos(t * 0.15 + 1) * 0.15), 1)
            default: point
            }
        }
    }

    private var colors: [Color] {
        let dark = scheme == .dark
        func c(_ hue: Double) -> Color {
            dark ? Color(hue: hue, saturation: 0.45, brightness: 0.22) : Color(hue: hue, saturation: 0.12, brightness: 1)
        }
        return [c(0.62), c(0.70), c(0.55), c(0.92), c(0.62), c(0.48), c(0.58), c(0.78), c(0.66)]
    }
}

extension View {
    /// iOS 18 zoom from a helper's blob into its thread; nothing elsewhere.
    @ViewBuilder
    func zoomSource(_ id: String, in namespace: Namespace.ID?) -> some View {
        #if os(iOS)
        if #available(iOS 18.0, *), let namespace {
            matchedTransitionSource(id: id, in: namespace)
        } else {
            self
        }
        #else
        self
        #endif
    }

    @ViewBuilder
    func zoomDestination(_ id: String, in namespace: Namespace.ID?) -> some View {
        #if os(iOS)
        if #available(iOS 18.0, *), let namespace {
            navigationTransition(.zoom(sourceID: id, in: namespace))
        } else {
            self
        }
        #else
        self
        #endif
    }
}

private struct ZoomNamespaceKey: EnvironmentKey {
    static let defaultValue: Namespace.ID? = nil
}

extension EnvironmentValues {
    var zoomNamespace: Namespace.ID? {
        get { self[ZoomNamespaceKey.self] }
        set { self[ZoomNamespaceKey.self] = newValue }
    }
}
