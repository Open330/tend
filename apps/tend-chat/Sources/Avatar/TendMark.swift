// Tend's own face in the chat and the app icon: Tend's four-room mark
// (the same rooms, colours and slanted wall as the Tend app), with the
// big white room turned into a speech bubble that looks back at you.
// Helpers are blobs; Tend is this, so the two never blur together.
import SwiftUI

struct TendMark: View {
    var size: CGFloat = 34

    var body: some View {
        Canvas { gc, canvas in Self.paint(&gc, canvas) }
            .frame(width: size, height: size)
            .clipShape(RoundedRectangle(cornerRadius: size * 0.24, style: .continuous))
            .shadow(color: .black.opacity(size >= 30 ? 0.12 : 0), radius: size * 0.06, y: size * 0.03)
            .accessibilityLabel("Tend")
    }

    /// Draws the mark filling `size`. Coordinates are the mark's own
    /// 56-unit grid (4…60), as in the Tend app's icon.
    static func paint(_ gc: inout GraphicsContext, _ size: CGSize) {
        let unit = size.width / 56
        func point(_ x: Double, _ y: Double) -> CGPoint { CGPoint(x: (x - 4) * unit, y: (y - 4) * unit) }
        func room(_ points: [(Double, Double)], _ color: Color) {
            var path = Path()
            path.addLines(points.map { point($0.0, $0.1) })
            path.closeSubpath()
            gc.fill(path, with: .color(color))
        }
        gc.fill(Path(CGRect(origin: .zero, size: size)), with: .linearGradient(
            Gradient(colors: [Color(red: 0.24, green: 0.26, blue: 0.31), Color(red: 0.11, green: 0.12, blue: 0.15)]),
            startPoint: .zero, endPoint: CGPoint(x: 0, y: size.height)))
        room([(4, 4), (20.734, 4), (24.082, 35.25), (4, 35.25)], Color(red: 1, green: 0.353, blue: 0.235))
        room([(26.266, 4), (60, 4), (60, 17.25), (27.685, 17.25)], Color(red: 1, green: 0.667, blue: 0.169))
        room([(4, 40.75), (24.672, 40.75), (26.734, 60), (4, 60)], Color(red: 0.247, green: 0.749, blue: 0.518))

        // The white room as a bubble: the same slanted left wall, round
        // corners, and a tail out of its lower left.
        let slope = (32.266 - 28.275) / (60 - 22.75)
        func wall(_ y: Double) -> Double { 28.275 + (y - 22.75) * slope }
        let top = 22.75, bottom = 53.0, right = 56.5, r = 5.0
        var bubble = Path()
        bubble.move(to: point(wall(top) + 2, top))
        bubble.addLine(to: point(right - r, top))
        bubble.addQuadCurve(to: point(right, top + r), control: point(right, top))
        bubble.addLine(to: point(right, bottom - r))
        bubble.addQuadCurve(to: point(right - r, bottom), control: point(right, bottom))
        bubble.addLine(to: point(wall(bottom) + 9, bottom))
        // The tail: a soft curve down to a point under the wall, then
        // straight back up along it.
        bubble.addQuadCurve(to: point(wall(58.6), 58.6), control: point(wall(bottom) + 3.6, bottom + 0.8))
        bubble.addLine(to: point(wall(bottom - 1), bottom - 1))
        bubble.addLine(to: point(wall(top + 2), top + 2))
        bubble.addQuadCurve(to: point(wall(top) + 2, top), control: point(wall(top), top))
        bubble.closeSubpath()
        gc.fill(bubble, with: .color(Color(red: 0.949, green: 0.953, blue: 0.961)))

        // Two eyes, like the avatars'.
        let ink = Color(red: 0.13, green: 0.14, blue: 0.18)
        for x in [39.4, 47.4] {
            let eye = CGRect(x: (x - 4 - 1.35) * unit, y: (35.2 - 4 - 2.7) * unit, width: 2.7 * unit, height: 5.4 * unit)
            gc.fill(Capsule().path(in: eye), with: .color(ink))
        }
    }
}
