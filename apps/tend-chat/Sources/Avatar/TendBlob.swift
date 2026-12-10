// The round, soft avatar every voice in Tend Chat wears: Tend itself and each
// helper (one agent session). A placeholder on purpose: a wobbling blob with
// eyes whose motion says what it is doing. Details (faces, accessories, a
// per-kind look) come later; callers only pass a look, a mood and a size.
import SwiftUI

/// What the blob shows, from the helper's state.
enum BlobMood: Sendable, Hashable {
    /// Ready, nothing going on.
    case calm
    /// Working: livelier wobble, eyes glance around.
    case working
    /// Waiting for the person: hops and wears a badge.
    case needsYou
    /// Just finished: happy closed eyes.
    case done
    /// Idle for a long time: eyes shut, slow breathing.
    case sleeping
    /// Its computer is unreachable: grey and still.
    case offline
}

/// The colours of one blob. Helpers get theirs from a stable hash of their
/// id, so a helper keeps its colour across launches and devices.
struct BlobLook: Sendable, Hashable {
    var hue: Double

    /// Tend's own blob.
    static let tend = BlobLook(hue: 0.62)

    static func seeded(_ seed: String) -> BlobLook {
        // FNV-1a: stable across runs, unlike Hasher.
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        for byte in seed.utf8 {
            hash ^= UInt64(byte)
            hash = hash &* 0x0000_0100_0000_01b3
        }
        // Twelve evenly spaced hues read as distinct; skip Tend's own.
        var slot = Int(hash % 12)
        if slot == 7 { slot = 2 }
        return BlobLook(hue: Double(slot) / 12)
    }

    func colors(_ mood: BlobMood) -> (light: Color, base: Color, deep: Color) {
        let saturation = mood == .offline ? 0.04 : 0.55
        return (
            Color(hue: hue, saturation: saturation * 0.55, brightness: 1.0),
            Color(hue: hue, saturation: saturation, brightness: mood == .offline ? 0.78 : 0.95),
            Color(hue: (hue + 0.04).truncatingRemainder(dividingBy: 1), saturation: saturation * 1.25, brightness: mood == .offline ? 0.6 : 0.78)
        )
    }
}

struct TendBlob: View {
    var look: BlobLook
    var mood: BlobMood
    var size: CGFloat = 40
    /// A phase so blobs side by side do not move in step.
    var phase: Double = 0
    /// Where it looks, each axis -1…1 (0 = straight ahead).
    var gaze: CGSize = .zero

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        TimelineView(.animation(minimumInterval: 1 / 30, paused: reduceMotion || mood == .offline)) { context in
            let time = context.date.timeIntervalSinceReferenceDate + phase * 7.3
            Canvas { gc, canvas in
                BlobPainter(look: look, mood: mood, time: reduceMotion ? 0 : time, gaze: gaze).paint(&gc, canvas)
            }
        }
        .frame(width: size, height: size)
        .overlay(alignment: .topTrailing) {
            if mood == .needsYou {
                Circle()
                    .fill(Color.orange)
                    .overlay(Text("!").font(.system(size: size * 0.2, weight: .heavy, design: .rounded)).foregroundStyle(.white))
                    .frame(width: size * 0.3, height: size * 0.3)
                    .overlay(Circle().stroke(.background, lineWidth: max(1, size * 0.03)))
                    .offset(x: size * 0.02, y: -size * 0.02)
            }
        }
        .accessibilityHidden(true)
    }
}

/// Draws one frame. Pure, so a snapshot renders the same as the screen.
struct BlobPainter {
    let look: BlobLook
    let mood: BlobMood
    let time: Double
    var gaze: CGSize = .zero

    private var energy: Double {
        switch mood {
        case .working: 1.0
        case .needsYou: 0.75
        case .calm, .done: 0.45
        case .sleeping: 0.25
        case .offline: 0
        }
    }

    func paint(_ gc: inout GraphicsContext, _ canvas: CGSize) {
        let side = min(canvas.width, canvas.height)
        let hop: Double = mood == .needsYou ? abs(sin(time * 3.2)) * side * 0.06 : 0
        let breath: Double = 1 + sin(time * (mood == .sleeping ? 0.9 : 1.7)) * 0.018 * max(energy, 0.4)
        let center = CGPoint(x: canvas.width / 2, y: canvas.height / 2 + side * 0.03 - hop)
        let radius = side * 0.40 * breath
        let colors = look.colors(mood)

        // Soft shadow on the ground, smaller while it hops.
        let shadowWidth = side * 0.62 * (1 - hop / side * 2.5)
        gc.fill(
            Ellipse().path(in: CGRect(x: canvas.width / 2 - shadowWidth / 2, y: canvas.height / 2 + side * 0.40, width: shadowWidth, height: side * 0.07)),
            with: .color(.black.opacity(0.10))
        )

        let body = blobPath(center: center, radius: radius)
        gc.fill(
            body,
            with: .radialGradient(
                Gradient(colors: [colors.light, colors.base, colors.deep]),
                center: CGPoint(x: center.x - radius * 0.35, y: center.y - radius * 0.45),
                startRadius: 0,
                endRadius: radius * 1.7
            )
        )
        // Gloss.
        gc.fill(
            Ellipse().path(in: CGRect(x: center.x - radius * 0.55, y: center.y - radius * 0.72, width: radius * 0.5, height: radius * 0.3)),
            with: .color(.white.opacity(mood == .offline ? 0.18 : 0.42))
        )

        paintFace(&gc, center: center, radius: radius)
    }

    /// A circle whose edge wobbles with two slow waves.
    private func blobPath(center: CGPoint, radius: Double) -> Path {
        let points = 64
        let amplitude = 0.022 + 0.03 * energy
        var path = Path()
        var vertices: [CGPoint] = []
        for index in 0..<points {
            let angle = Double(index) / Double(points) * 2 * .pi
            let wobble = 1
                + amplitude * sin(3 * angle + time * 1.9)
                + amplitude * 0.6 * sin(5 * angle - time * 1.3)
                // Slightly wider at the bottom: sits like a soft toy.
                + 0.04 * max(0, sin(angle))
            vertices.append(CGPoint(x: center.x + cos(angle) * radius * wobble, y: center.y + sin(angle) * radius * wobble))
        }
        // Smooth closed curve through the midpoints.
        func mid(_ a: CGPoint, _ b: CGPoint) -> CGPoint { CGPoint(x: (a.x + b.x) / 2, y: (a.y + b.y) / 2) }
        path.move(to: mid(vertices[points - 1], vertices[0]))
        for index in 0..<points {
            let next = vertices[(index + 1) % points]
            path.addQuadCurve(to: mid(vertices[index], next), control: vertices[index])
        }
        path.closeSubpath()
        return path
    }

    private func paintFace(_ gc: inout GraphicsContext, center: CGPoint, radius: Double) {
        let ink = Color(white: 0.13)
        let eyeGap = radius * 0.36
        let eyeY = center.y - radius * 0.02 + gaze.height * radius * 0.1
        // Working: the eyes glance left and right.
        let glance = (mood == .working && gaze == .zero ? sin(time * 1.1) * radius * 0.09 : 0) + gaze.width * radius * 0.12
        let eyeWidth = radius * 0.17
        let eyeHeight = radius * 0.26

        switch mood {
        case .done:
            // ^ ^
            for side in [-1.0, 1.0] {
                var arc = Path()
                let x = center.x + side * eyeGap
                arc.move(to: CGPoint(x: x - eyeWidth * 0.75, y: eyeY + eyeHeight * 0.15))
                arc.addQuadCurve(to: CGPoint(x: x + eyeWidth * 0.75, y: eyeY + eyeHeight * 0.15), control: CGPoint(x: x, y: eyeY - eyeHeight * 0.55))
                gc.stroke(arc, with: .color(ink), style: StrokeStyle(lineWidth: radius * 0.09, lineCap: .round))
            }
        case .sleeping, .offline:
            // – –
            for side in [-1.0, 1.0] {
                var line = Path()
                let x = center.x + side * eyeGap
                line.move(to: CGPoint(x: x - eyeWidth * 0.6, y: eyeY + eyeHeight * 0.1))
                line.addLine(to: CGPoint(x: x + eyeWidth * 0.6, y: eyeY + eyeHeight * 0.1))
                gc.stroke(line, with: .color(ink.opacity(mood == .offline ? 0.45 : 1)), style: StrokeStyle(lineWidth: radius * 0.08, lineCap: .round))
            }
        case .calm, .working, .needsYou:
            // Blinks for 0.14 s every ~4.5 s.
            let cycle = (time + look.hue * 3).truncatingRemainder(dividingBy: 4.5)
            let open = cycle < 0.14 ? 0.12 : 1.0
            let height = eyeHeight * (mood == .needsYou ? 1.12 : 1) * open
            for side in [-1.0, 1.0] {
                let rect = CGRect(x: center.x + side * eyeGap - eyeWidth / 2 + glance, y: eyeY - height / 2, width: eyeWidth, height: height)
                gc.fill(Ellipse().path(in: rect), with: .color(ink))
                if open > 0.5 {
                    gc.fill(
                        Ellipse().path(in: CGRect(x: rect.minX + eyeWidth * 0.18, y: rect.minY + height * 0.14, width: eyeWidth * 0.38, height: eyeWidth * 0.38)),
                        with: .color(.white.opacity(0.9))
                    )
                }
            }
        }

        // Cheeks.
        if mood != .offline {
            for side in [-1.0, 1.0] {
                gc.fill(
                    Ellipse().path(in: CGRect(x: center.x + side * radius * 0.62 - radius * 0.11, y: eyeY + radius * 0.2, width: radius * 0.22, height: radius * 0.12)),
                    with: .color(Color(hue: 0.97, saturation: 0.5, brightness: 1).opacity(0.45))
                )
            }
        }

        // Mouth: an "o" when it needs you, a small smile otherwise.
        let mouthY = eyeY + radius * 0.3
        if mood == .needsYou {
            gc.fill(Ellipse().path(in: CGRect(x: center.x - radius * 0.07, y: mouthY - radius * 0.05, width: radius * 0.14, height: radius * 0.14)), with: .color(ink))
        } else if mood != .offline {
            var smile = Path()
            let width = radius * (mood == .done ? 0.22 : 0.15)
            smile.move(to: CGPoint(x: center.x - width, y: mouthY))
            smile.addQuadCurve(to: CGPoint(x: center.x + width, y: mouthY), control: CGPoint(x: center.x, y: mouthY + radius * (mood == .done ? 0.2 : 0.12)))
            gc.stroke(smile, with: .color(ink), style: StrokeStyle(lineWidth: radius * 0.07, lineCap: .round))
        }

        // Sleeping: a small "z" drifting up.
        if mood == .sleeping {
            let drift = (time * 0.4).truncatingRemainder(dividingBy: 1)
            let text = Text("z").font(.system(size: radius * 0.4, weight: .bold, design: .rounded)).foregroundStyle(ink.opacity(1 - drift))
            gc.draw(text, at: CGPoint(x: center.x + radius * 0.8, y: center.y - radius * (0.7 + drift * 0.5)))
        }
    }
}

#Preview("Moods") {
    HStack(spacing: 16) {
        TendBlob(look: .tend, mood: .calm, size: 64)
        TendBlob(look: .seeded("a"), mood: .working, size: 64)
        TendBlob(look: .seeded("b"), mood: .needsYou, size: 64)
        TendBlob(look: .seeded("c"), mood: .done, size: 64)
        TendBlob(look: .seeded("d"), mood: .sleeping, size: 64)
        TendBlob(look: .seeded("e"), mood: .offline, size: 64)
    }
    .padding()
}
