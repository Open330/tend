// The avatar every voice in Tend Chat wears: Tend itself and each helper
// (one agent session). Each starts from a simple geometric shape (an orb,
// a squircle, a pebble, a soft triangle, a clover, a bloom) painted like a
// soft vinyl toy: a two-tone gradient, a top light, a shaded underside and
// a thin rim. The face stays minimal (two capsule eyes) so the shape and
// colour carry the character; the motion says what it is doing.
import SwiftUI

/// What the avatar shows, from the helper's state.
enum BlobMood: Sendable, Hashable {
    /// Ready, nothing going on.
    case calm
    /// Working: sways, petals turn, eyes glance around.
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

/// The geometric base of an avatar.
enum BlobShape: String, CaseIterable, Codable, Sendable, Hashable {
    case orb
    case squircle
    case pebble
    case tri
    case clover
    case bloom
    /// The helper's initial in a heavy rounded face, as the body itself.
    case letter

    var label: String {
        switch self {
        case .orb: String(localized: "Orb")
        case .squircle: String(localized: "Squircle")
        case .pebble: String(localized: "Pebble")
        case .tri: String(localized: "Triangle")
        case .clover: String(localized: "Clover")
        case .bloom: String(localized: "Bloom")
        case .letter: String(localized: "Letter")
        }
    }

    /// Distance from the centre at `angle` (0 = right, π/2 = down), before
    /// normalising; `spin` turns the outline (petals) without the face.
    func rawRadius(_ angle: Double, spin: Double) -> Double {
        let a = angle - spin
        switch self {
        case .orb, .letter:
            return 1
        case .squircle:
            return Self.superellipse(a, width: 1, height: 1, power: 4.2)
        case .pebble:
            return Self.superellipse(angle, width: 1.1, height: 0.9, power: 2.5)
        case .tri:
            // Pointing up, sides gently puffed: smooth everywhere.
            let t = a + .pi / 2
            return 1 + 0.13 * cos(3 * t) + 0.018 * cos(6 * t)
        case .clover:
            return 1 + 0.11 * cos(4 * (a + .pi / 4))
        case .bloom:
            return 1 + 0.06 * cos(6 * a)
        }
    }

    private static func superellipse(_ angle: Double, width: Double, height: Double, power: Double) -> Double {
        let x = pow(abs(cos(angle)) / width, power)
        let y = pow(abs(sin(angle)) / height, power)
        return pow(x + y, -1 / power)
    }

    /// Where the face sits, as a share of the radius (the triangle's is lower).
    var faceDrop: Double { self == .tri ? 0.14 : self == .pebble ? 0.06 : self == .letter ? 0 : 0.02 }
    /// Whether the outline turns while it works.
    var spins: Bool { self == .clover || self == .bloom }

    /// Each shape's mean radius, so every shape covers about the same area.
    static let meanRadius: [BlobShape: Double] = Dictionary(uniqueKeysWithValues: allCases.map { shape in
        let samples = 180
        let total = (0..<samples).reduce(0.0) { sum, index in
            sum + shape.rawRadius(Double(index) / Double(samples) * 2 * .pi, spin: 0)
        }
        return (shape, total / Double(samples))
    })

    func radius(_ angle: Double, spin: Double) -> Double {
        rawRadius(angle, spin: spin) / (Self.meanRadius[self] ?? 1)
    }
}

/// The colours and shape of one avatar. Helpers get theirs from a stable
/// hash of their id, so a helper keeps its look across launches and
/// devices; Settings can change both.
struct BlobLook: Sendable, Hashable, Codable {
    var hue: Double
    var shape: BlobShape = .orb
    /// The character a `.letter` avatar is made of.
    var letter: String = "T"

    /// Tend's own: a calm blue orb.
    static let tend = BlobLook(hue: 0.62, shape: .orb)

    /// Twelve evenly spaced hues read as distinct; Tend's own is skipped.
    static let hues: [Double] = (0..<12).filter { $0 != 7 }.map { Double($0) / 12 }
    /// Helpers wear every shape but Tend's orb by default.
    static let helperShapes: [BlobShape] = [.squircle, .pebble, .tri, .clover, .bloom]

    static func seeded(_ seed: String, letter: String = "T") -> BlobLook {
        // FNV-1a: stable across runs, unlike Hasher.
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        for byte in seed.utf8 {
            hash ^= UInt64(byte)
            hash = hash &* 0x0000_0100_0000_01b3
        }
        let hue = hues[Int(hash % UInt64(hues.count))]
        let shape = helperShapes[Int((hash >> 17) % UInt64(helperShapes.count))]
        return BlobLook(hue: hue, shape: shape, letter: letter)
    }

    /// "cache-warmup" → "C"; nothing usable → "T". A Hangul syllable gives
    /// its first consonant ("캐시-워밍업" → "ㅋ"): one simple stroke shape,
    /// where a whole syllable breaks into pieces.
    static func initial(of text: String) -> String {
        guard let first = text.first(where: { $0.isLetter || $0.isNumber }) else { return "T" }
        if let scalar = first.unicodeScalars.first, (0xAC00...0xD7A3).contains(scalar.value) {
            let leads = Array("ㄱㄲㄴㄷㄸㄹㅁㅂㅃㅅㅆㅇㅈㅉㅊㅋㅌㅍㅎ")
            return String(leads[Int(scalar.value - 0xAC00) / 588])
        }
        return String(first).uppercased()
    }

    struct Palette {
        let top: Color
        let bottom: Color
        let glow: Color
        let shade: Color
        let ink: Color
        /// Light coming up through the body: warmer and brighter.
        var core: Color = .white
    }

    func palette(_ mood: BlobMood) -> Palette {
        if mood == .offline {
            return Palette(
                top: Color(white: 0.9), bottom: Color(white: 0.72), glow: Color(white: 0.95),
                shade: Color(white: 0.45), ink: Color(white: 0.35)
            )
        }
        func shifted(_ by: Double) -> Double { (hue + by + 1).truncatingRemainder(dividingBy: 1) }
        return Palette(
            top: Color(hue: shifted(-0.025), saturation: 0.34, brightness: 1.0),
            bottom: Color(hue: shifted(0.03), saturation: 0.72, brightness: 0.88),
            glow: Color(hue: shifted(-0.08), saturation: 0.22, brightness: 1.0),
            shade: Color(hue: shifted(0.05), saturation: 0.85, brightness: 0.55),
            ink: Color(hue: shifted(0.02), saturation: 0.5, brightness: 0.2),
            core: Color(hue: shifted(-0.04), saturation: 0.32, brightness: 1.0)
        )
    }
}

struct TendBlob: View {
    var look: BlobLook
    var mood: BlobMood
    var size: CGFloat = 40
    /// A phase so avatars side by side do not move in step.
    var phase: Double = 0
    /// Where it looks, each axis -1…1 (0 = straight ahead).
    var gaze: CGSize = .zero
    /// Moves on its own. Off for avatars that repeat down a list (every
    /// message has one): a still picture costs nothing while you scroll.
    var live = true

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.calmMotion) private var calm
    @Environment(\.blobFinish) private var finish

    var body: some View {
        Group {
            if live && !reduceMotion && mood != .offline {
                // Small ones move less and need fewer frames.
                TimelineView(.animation(minimumInterval: calm ? 1 / 12 : size < 56 ? 1 / 20 : 1 / 30)) { context in
                    let time = context.date.timeIntervalSinceReferenceDate + phase * 7.3
                    Canvas { gc, canvas in
                        BlobPainter(look: look, mood: mood, time: time, gaze: gaze, calm: calm, finish: finish).paint(&gc, canvas)
                    }
                }
            } else {
                // A held pose: eyes open, mid-breath.
                Canvas { gc, canvas in
                    BlobPainter(look: look, mood: mood, time: 0.7 + phase, gaze: gaze, calm: true, still: true, finish: finish, rich: true).paint(&gc, canvas)
                }
            }
        }
        .frame(width: size, height: size)
        .overlay(alignment: .topTrailing) {
            // The pulse only on big, live avatars: a forever-running ring
            // makes everything drawn around it redraw too.
            if mood == .needsYou { NeedsYouBadge(size: size, pulses: live && size >= 44) }
        }
        .accessibilityHidden(true)
    }
}

/// The small orange "!" a helper wears while it waits for you, with a ring
/// that keeps pulsing out of it.
private struct NeedsYouBadge: View {
    let size: CGFloat
    var pulses = true
    @State private var pulse = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let side = max(9, size * 0.3)
        ZStack {
            Circle()
                .stroke(Color.orange.opacity(pulse ? 0 : 0.55), lineWidth: 1.5)
                .scaleEffect(pulse ? 1.9 : 1)
            Circle()
                .fill(LinearGradient(colors: [Color(hue: 0.09, saturation: 0.75, brightness: 1), Color(hue: 0.05, saturation: 0.85, brightness: 0.95)], startPoint: .top, endPoint: .bottom))
                .overlay(Text("!").font(.system(size: side * 0.66, weight: .heavy, design: .rounded)).foregroundStyle(.white))
                .overlay(Circle().stroke(.white.opacity(0.9), lineWidth: max(1, size * 0.025)))
        }
        .frame(width: side, height: side)
        .offset(x: size * 0.02, y: -size * 0.01)
        .onAppear {
            guard pulses, !reduceMotion else { return }
            withAnimation(.easeOut(duration: 1.4).repeatForever(autoreverses: false)) { pulse = true }
        }
    }
}

/// Draws one frame. Pure, so a snapshot renders the same as the screen.
struct BlobPainter {
    let look: BlobLook
    let mood: BlobMood
    let time: Double
    var gaze: CGSize = .zero
    var calm = false
    /// A held pose: upright, not mid-hop or mid-turn.
    var still = false
    var finish: BlobFinish = .clay
    /// Blurs allowed (big, or drawn once); gradients only otherwise.
    var rich: Bool? = nil

    private var energy: Double {
        let base: Double = switch mood {
        case .working: 1.0
        case .needsYou: 0.8
        case .calm, .done: 0.45
        case .sleeping: 0.25
        case .offline: 0
        }
        return still ? 0 : calm ? base * 0.4 : base
    }

    /// Frames painted, for the benchmark (`--bench-chat`).
    nonisolated(unsafe) static var paints = 0

    func paint(_ gc: inout GraphicsContext, _ canvas: CGSize) {
        Self.paints &+= 1
        let side = min(canvas.width, canvas.height)
        // Blurs are the expensive part: big ones and still pictures (drawn
        // once) get them; small moving ones use gradients.
        let detail = rich ?? (side >= 56)
        let shape = look.shape
        // needsYou: a hop every 1.6 s, squashing on the way down.
        let hopPhase = (time * 1.25).truncatingRemainder(dividingBy: 2)
        let hopping = mood == .needsYou && !calm && !still && hopPhase < 1
        let hop = hopping ? sin(hopPhase * .pi) * side * 0.07 : 0
        let land = hopping || still ? 0 : (mood == .needsYou && !calm ? max(0, 1 - (hopPhase - 1) * 5) : 0)
        // Breathing: taller as it breathes in, a touch narrower.
        let breath = sin(time * (mood == .sleeping ? 0.9 : 1.6)) * 0.022 * max(energy, 0.35)
        let squashY = 1 + breath - land * 0.08 + (hopping ? 0.04 : 0)
        let squashX = 1 - breath * 0.6 + land * 0.07 - (hopping ? 0.025 : 0)
        // Working: a slow sway; spinning shapes turn their outline instead.
        let sway = mood == .working && !shape.spins ? sin(time * 2.1) * 0.07 * energy : 0
        let spin = still ? 0 : mood == .working && shape.spins ? time * 0.6 : sin(time * 0.35) * 0.04
        let radius = side * 0.36
        let ground = canvas.height / 2 + side * 0.40
        let center = CGPoint(x: canvas.width / 2, y: ground - radius * squashY * 1.06 - hop)

        // A soft shadow tinted by the body's own colour: grey reads as dirt,
        // a coloured one as light passing through something soft.
        let lift = hop / (side * 0.07 + 0.0001)
        let shadowWidth = side * 0.6 * (1 - lift * 0.25) * squashX
        let shadowRect = CGRect(x: canvas.width / 2 - shadowWidth / 2, y: ground - side * 0.04, width: shadowWidth, height: side * 0.085)
        let shadowColor = mood == .offline ? Color.black : look.palette(mood).shade
        if detail {
            gc.drawLayer { layer in
                layer.addFilter(.blur(radius: side * 0.035))
                layer.fill(Ellipse().path(in: shadowRect), with: .color(shadowColor.opacity(0.30 - lift * 0.1)))
            }
        } else {
            gc.fill(Ellipse().path(in: shadowRect.insetBy(dx: -side * 0.04, dy: -side * 0.015)), with: .radialGradient(
                Gradient(colors: [shadowColor.opacity(0.30 - lift * 0.1), shadowColor.opacity(0)]),
                center: CGPoint(x: shadowRect.midX, y: shadowRect.midY), startRadius: 0, endRadius: shadowWidth * 0.6
            ))
        }

        let body: Path
        var face = CGPoint(x: center.x + sway * radius * 0.6, y: center.y + radius * shape.faceDrop * squashY)
        var faceRadius = radius
        if shape == .letter {
            let glyph = GlyphShapes.shared.entry(look.letter)
            let pivot = radius * squashY
            let place = CGAffineTransform(translationX: center.x, y: center.y + pivot)
                .rotated(by: sway)
                .translatedBy(x: 0, y: -pivot)
                .scaledBy(x: radius * squashX, y: radius * squashY)
            body = glyph.path.applying(place)
            face = glyph.face.applying(place)
        } else {
            body = outline(shape, center: center, radius: radius, sx: squashX, sy: squashY, spin: spin, tilt: sway)
        }
        let colors = look.palette(mood)
        let box = body.boundingRect

        if detail {
            // Edges blend instead of cutting: the whole body is drawn a
            // hair out of focus; the face, drawn after, stays crisp.
            gc.drawLayer { soft in
                soft.addFilter(.blur(radius: max(0.35, side * 0.006)))
                shade(&soft, body: body, box: box, center: center, radius: radius, colors: colors, detail: true)
            }
        } else {
            shade(&gc, body: body, box: box, center: center, radius: radius, colors: colors, detail: false)
        }

        paintFace(&gc, center: face, radius: faceRadius, colors: colors, squash: squashY)
    }

    /// The body's surface. Clay: matte, lit broadly from the upper left,
    /// with light glowing up through the base and a soft fresnel edge.
    /// Jelly: the same, translucent and glossy, with a bright core and a
    /// crisp highlight. Without `detail` (small, moving), gradients only.
    private func shade(_ gc: inout GraphicsContext, body: Path, box: CGRect, center: CGPoint, radius: Double, colors: BlobLook.Palette, detail: Bool) {
        let jelly = finish == .jelly && mood != .offline
        gc.fill(body, with: .linearGradient(
            Gradient(colors: [colors.top, colors.bottom]),
            startPoint: CGPoint(x: box.midX - box.width * 0.15, y: box.minY),
            endPoint: CGPoint(x: box.midX + box.width * 0.15, y: box.maxY)
        ))
        gc.drawLayer { layer in
            layer.clip(to: body)
            // Key light: broad and soft, from the upper left.
            layer.fill(body, with: .radialGradient(
                Gradient(colors: [colors.glow.opacity(jelly ? 0.55 : 0.75), colors.glow.opacity(0)]),
                center: CGPoint(x: box.minX + box.width * 0.3, y: box.minY + box.height * 0.22),
                startRadius: 0, endRadius: box.width * 0.7
            ))
            // Light through the base (subsurface): warmer, from below.
            layer.fill(body, with: .radialGradient(
                Gradient(colors: [colors.core.opacity(jelly ? 0.75 : 0.5), colors.core.opacity(0)]),
                center: CGPoint(x: box.midX, y: box.maxY - box.height * 0.08),
                startRadius: 0, endRadius: box.width * (jelly ? 0.55 : 0.5)
            ))
            if jelly {
                // A clear core, as if you could see into it.
                layer.fill(body, with: .radialGradient(
                    Gradient(colors: [.white.opacity(0.22), .white.opacity(0)]),
                    center: CGPoint(x: box.midX, y: box.midY + box.height * 0.05),
                    startRadius: 0, endRadius: box.width * 0.38
                ))
            }
            if detail {
                // Ambient occlusion on the underside.
                layer.drawLayer { occlusion in
                    occlusion.addFilter(.blur(radius: radius * 0.2))
                    occlusion.translateBy(x: 0, y: -radius * 0.16)
                    occlusion.stroke(body, with: .color(colors.shade.opacity(mood == .offline ? 0.2 : 0.26)), lineWidth: radius * 0.36)
                }
                // Fresnel: a soft bright edge, strongest on top.
                layer.drawLayer { fresnel in
                    fresnel.addFilter(.blur(radius: radius * 0.07))
                    fresnel.translateBy(x: 0, y: radius * 0.05)
                    fresnel.stroke(body, with: .linearGradient(
                        Gradient(colors: [.white.opacity(jelly ? 0.85 : 0.6), .white.opacity(0.05)]),
                        startPoint: CGPoint(x: box.midX, y: box.minY), endPoint: CGPoint(x: box.midX, y: box.midY + box.height * 0.2)
                    ), lineWidth: radius * 0.16)
                }
            } else {
                layer.fill(body, with: .linearGradient(
                    Gradient(stops: [.init(color: colors.shade.opacity(0), location: 0.55), .init(color: colors.shade.opacity(0.24), location: 1)]),
                    startPoint: CGPoint(x: box.midX, y: box.minY), endPoint: CGPoint(x: box.midX, y: box.maxY)
                ))
            }
            // Highlight: a soft sheen on clay, a crisp glint on jelly.
            let sheen = CGRect(x: center.x - radius * 0.6, y: box.minY + radius * 0.16, width: radius * 0.58, height: radius * 0.3)
            if jelly {
                layer.fill(Ellipse().path(in: sheen.insetBy(dx: radius * 0.04, dy: radius * 0.05)), with: .linearGradient(
                    Gradient(colors: [.white.opacity(0.9), .white.opacity(0.15)]),
                    startPoint: CGPoint(x: sheen.midX, y: sheen.minY), endPoint: CGPoint(x: sheen.midX, y: sheen.maxY)
                ))
                let dot = radius * 0.09
                layer.fill(Circle().path(in: CGRect(x: sheen.maxX + radius * 0.02, y: sheen.minY + radius * 0.02, width: dot, height: dot)), with: .color(.white.opacity(0.85)))
            } else {
                layer.fill(Ellipse().path(in: sheen.insetBy(dx: -radius * 0.1, dy: -radius * 0.08)), with: .radialGradient(
                    Gradient(colors: [.white.opacity(mood == .offline ? 0.25 : 0.42), .white.opacity(0)]),
                    center: CGPoint(x: sheen.midX, y: sheen.midY), startRadius: 0, endRadius: sheen.width * 0.7
                ))
            }
        }
    }

    /// The shape's outline, squashed and tilted, as a smooth closed curve.
    private func outline(_ shape: BlobShape, center: CGPoint, radius: Double, sx: Double, sy: Double, spin: Double, tilt: Double) -> Path {
        let count = 96
        // A tiny live wobble keeps it soft without looking noisy.
        let wobble = 0.006 + 0.01 * energy
        var points: [CGPoint] = []
        points.reserveCapacity(count)
        for index in 0..<count {
            let angle = Double(index) / Double(count) * 2 * .pi
            var r = shape.radius(angle, spin: spin) * (1 + wobble * sin(3 * angle + time * 1.7))
            // Sits like a soft toy: a little fuller at the bottom.
            r *= 1 + 0.035 * max(0, sin(angle))
            let x = cos(angle) * r * radius * sx
            let y = sin(angle) * r * radius * sy
            // Tilt around the bottom so a sway reads as weight shifting.
            let pivotY = radius * sy
            let rx = x * cos(tilt) - (y - pivotY) * sin(tilt)
            let ry = x * sin(tilt) + (y - pivotY) * cos(tilt) + pivotY
            points.append(CGPoint(x: center.x + rx, y: center.y + ry))
        }
        // Catmull-Rom through every point, as cubic Béziers.
        var path = Path()
        path.move(to: points[0])
        for index in 0..<count {
            let p0 = points[(index - 1 + count) % count]
            let p1 = points[index]
            let p2 = points[(index + 1) % count]
            let p3 = points[(index + 2) % count]
            let c1 = CGPoint(x: p1.x + (p2.x - p0.x) / 6, y: p1.y + (p2.y - p0.y) / 6)
            let c2 = CGPoint(x: p2.x - (p3.x - p1.x) / 6, y: p2.y - (p3.y - p1.y) / 6)
            path.addCurve(to: p2, control1: c1, control2: c2)
        }
        path.closeSubpath()
        return path
    }

    private func paintFace(_ gc: inout GraphicsContext, center: CGPoint, radius: Double, colors: BlobLook.Palette, squash: Double) {
        let ink = colors.ink
        let gap = radius * 0.31
        let eyeY = center.y - radius * 0.04 + gaze.height * radius * 0.1
        // Working: the eyes glance left and right.
        let glance = (mood == .working && gaze == .zero ? sin(time * 1.1) * radius * 0.08 : 0) + gaze.width * radius * 0.12
        let eyeWidth = radius * 0.15
        let eyeHeight = radius * 0.29 * squash

        switch mood {
        case .done:
            // Happy arcs: ◠ ◠
            for side in [-1.0, 1.0] {
                var arc = Path()
                let x = center.x + side * gap
                arc.move(to: CGPoint(x: x - eyeWidth * 0.85, y: eyeY + eyeHeight * 0.12))
                arc.addQuadCurve(to: CGPoint(x: x + eyeWidth * 0.85, y: eyeY + eyeHeight * 0.12), control: CGPoint(x: x, y: eyeY - eyeHeight * 0.6))
                gc.stroke(arc, with: .color(ink), style: StrokeStyle(lineWidth: radius * 0.085, lineCap: .round))
            }
        case .sleeping, .offline:
            // Shut: ‿ ‿
            for side in [-1.0, 1.0] {
                var arc = Path()
                let x = center.x + side * gap
                arc.move(to: CGPoint(x: x - eyeWidth * 0.75, y: eyeY))
                arc.addQuadCurve(to: CGPoint(x: x + eyeWidth * 0.75, y: eyeY), control: CGPoint(x: x, y: eyeY + eyeHeight * 0.32))
                gc.stroke(arc, with: .color(ink.opacity(mood == .offline ? 0.5 : 0.9)), style: StrokeStyle(lineWidth: radius * 0.07, lineCap: .round))
            }
        case .calm where look.shape == .letter, .working where look.shape == .letter, .needsYou where look.shape == .letter:
            // Letters wear googly eyes: white, ringed, with a pupil that
            // looks around. They read as eyes on any outline, even where
            // they hang over a gap in the glyph.
            let cycle = (time + look.hue * 3).truncatingRemainder(dividingBy: 4.5)
            let open = cycle < 0.14 ? 0.15 : 1.0
            let eye = radius * 0.34
            let lookX = glance / (radius * 0.12 + 0.001) * 0.18 + gaze.width * 0.1
            for side in [-1.0, 1.0] {
                let mid = CGPoint(x: center.x + side * radius * 0.21, y: eyeY)
                let rect = CGRect(x: mid.x - eye / 2, y: mid.y - eye * open / 2, width: eye, height: eye * open)
                gc.fill(Ellipse().path(in: rect), with: .color(.white))
                gc.stroke(Ellipse().path(in: rect), with: .color(ink.opacity(0.55)), lineWidth: max(0.6, radius * 0.025))
                if open > 0.5 {
                    let pupil = eye * (mood == .needsYou ? 0.6 : 0.5)
                    let px = mid.x + lookX * eye * 0.5 - pupil / 2
                    let py = mid.y + eye * 0.08 + gaze.height * eye * 0.12 - pupil / 2
                    gc.fill(Circle().path(in: CGRect(x: px, y: py, width: pupil, height: pupil)), with: .color(ink))
                    if radius > 8 {
                        gc.fill(Circle().path(in: CGRect(x: px + pupil * 0.18, y: py + pupil * 0.14, width: pupil * 0.34, height: pupil * 0.34)), with: .color(.white.opacity(0.9)))
                    }
                }
            }
        case .calm, .working, .needsYou:
            // Capsule eyes that blink for 0.14 s every ~4.5 s.
            let cycle = (time + look.hue * 3).truncatingRemainder(dividingBy: 4.5)
            let open = cycle < 0.14 ? 0.1 : 1.0
            let height = eyeHeight * (mood == .needsYou ? 1.1 : 1) * open
            for side in [-1.0, 1.0] {
                let rect = CGRect(x: center.x + side * gap - eyeWidth / 2 + glance, y: eyeY - height / 2, width: eyeWidth, height: max(height, radius * 0.04))
                gc.fill(Capsule().path(in: rect), with: .color(ink))
                if open > 0.5, radius > 8 {
                    // Glass eyes: two catchlights.
                    let dot = eyeWidth * 0.46
                    gc.fill(Circle().path(in: CGRect(x: rect.minX + eyeWidth * 0.14, y: rect.minY + height * 0.1, width: dot, height: dot)), with: .color(.white.opacity(0.95)))
                    let small = eyeWidth * 0.22
                    gc.fill(Circle().path(in: CGRect(x: rect.maxX - eyeWidth * 0.38, y: rect.maxY - height * 0.3, width: small, height: small)), with: .color(.white.opacity(0.6)))
                }
            }
        }

        // Blush, soft-edged, only when there is room for it.
        if mood != .offline, radius > 10, look.shape != .letter {
            let blush = Color(hue: 0.98, saturation: 0.55, brightness: 1)
            for side in [-1.0, 1.0] {
                let rect = CGRect(x: center.x + side * radius * 0.56 - radius * 0.12, y: eyeY + radius * 0.15, width: radius * 0.24, height: radius * 0.14)
                gc.fill(Ellipse().path(in: rect), with: .radialGradient(
                    Gradient(colors: [blush.opacity(0.42), blush.opacity(0)]),
                    center: CGPoint(x: rect.midX, y: rect.midY), startRadius: 0, endRadius: rect.width * 0.5
                ))
            }
        }

        // A mouth only when it says something: "o" asking, a grin when done.
        let mouthY = eyeY + radius * 0.27
        if mood == .needsYou {
            gc.fill(Capsule().path(in: CGRect(x: center.x - radius * 0.055, y: mouthY - radius * 0.04, width: radius * 0.11, height: radius * 0.13)), with: .color(ink))
        } else if mood == .done {
            var smile = Path()
            let width = radius * 0.13
            smile.move(to: CGPoint(x: center.x - width, y: mouthY - radius * 0.02))
            smile.addQuadCurve(to: CGPoint(x: center.x + width, y: mouthY - radius * 0.02), control: CGPoint(x: center.x, y: mouthY + radius * 0.13))
            gc.stroke(smile, with: .color(ink), style: StrokeStyle(lineWidth: radius * 0.065, lineCap: .round))
        }

        // Sleeping: a small "z" drifting up.
        if mood == .sleeping {
            let drift = (time * 0.4).truncatingRemainder(dividingBy: 1)
            let text = Text("z").font(.system(size: radius * 0.4, weight: .bold, design: .rounded)).foregroundStyle(ink.opacity(0.7 * (1 - drift)))
            gc.draw(text, at: CGPoint(x: center.x + radius * 0.85, y: center.y - radius * (0.75 + drift * 0.5)))
        }
    }
}

/// How an avatar's surface is finished (Settings → Texture).
enum BlobFinish: String, CaseIterable, Codable, Sendable {
    /// Matte and soft, like a plush or clay toy.
    case clay
    /// Glossy and translucent, like a gummy.
    case jelly

    var label: String { self == .clay ? String(localized: "Soft matte") : String(localized: "Glossy jelly") }
}

private struct BlobFinishKey: EnvironmentKey {
    static let defaultValue = BlobFinish.clay
}

private struct CalmMotionKey: EnvironmentKey {
    static let defaultValue = false
}

extension EnvironmentValues {
    var blobFinish: BlobFinish {
        get { self[BlobFinishKey.self] }
        set { self[BlobFinishKey.self] = newValue }
    }

    /// Settings → Motion → Calm: slower, smaller movement everywhere.
    var calmMotion: Bool {
        get { self[CalmMotionKey.self] }
        set { self[CalmMotionKey.self] = newValue }
    }
}

#Preview("Shapes and moods") {
    VStack(spacing: 16) {
        HStack(spacing: 16) {
            ForEach(BlobShape.allCases, id: \.self) { shape in
                TendBlob(look: BlobLook(hue: 0.08 * Double(shape.hashValue % 12), shape: shape), mood: .calm, size: 64)
            }
        }
        HStack(spacing: 16) {
            TendBlob(look: .tend, mood: .calm, size: 64)
            TendBlob(look: .seeded("a"), mood: .working, size: 64)
            TendBlob(look: .seeded("b"), mood: .needsYou, size: 64)
            TendBlob(look: .seeded("c"), mood: .done, size: 64)
            TendBlob(look: .seeded("d"), mood: .sleeping, size: 64)
            TendBlob(look: .seeded("e"), mood: .offline, size: 64)
        }
    }
    .padding()
}
