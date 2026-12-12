// A room's character. A session with one helper is that helper's blob. With
// several, it is one round character cut into slices, one per helper in
// its colour; when you pick who to talk to, the slices come apart into
// each helper's own blob, side by side, and go back together after.
import SwiftUI

struct CrewFace: View {
    let crew: Crew
    var size: CGFloat = 36
    /// Apart: every helper on its own, to pick one.
    var split = false
    /// The one messages go to: ringed when apart.
    var selected: String? = nil
    var pieceSize: CGFloat = 30
    var spacing: CGFloat = 10
    /// "+15" on a room of more than `most` helpers (off in the list,
    /// where it is one more thing to read).
    var showsCount = true
    var onPick: ((String) -> Void)? = nil

    /// More than this and the room shows the first ones and a count.
    static let most = 8
    /// Below this size slices cannot be told apart: the room shows the
    /// helper that leads it, with how many share the room.
    static let smallest: CGFloat = 28

    var body: some View {
        if let one = crew.single {
            TendBlob(look: one.look, mood: one.state.mood, size: size, phase: one.look.hue, live: false)
                .contentShape(Rectangle())
                .onTapGesture { onPick?(one.id) }
        } else if size < Self.smallest, !split, let lead = crew.lead ?? crew.members.first {
            TendBlob(look: lead.look, mood: crew.state.mood, size: size, phase: lead.look.hue, live: false)
                .overlay(alignment: .bottomTrailing) {
                    Text("\(crew.members.count)")
                        .font(.system(size: max(7, size * 0.36), weight: .heavy, design: .rounded))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 2.5)
                        .frame(minWidth: size * 0.5)
                        .background(Theme.tint(crew.look), in: Capsule())
                        .overlay(Capsule().stroke(Theme.paper, lineWidth: 1))
                        .offset(x: size * 0.18, y: size * 0.12)
                }
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(String(localized: "\(crew.name), \(crew.members.count) helpers"))
        } else {
            pieces
        }
    }

    private var shown: [Helper] { Array(crew.members.prefix(Self.most)) }

    private var pieces: some View {
        let members = shown
        let count = members.count
        let base = max(size, pieceSize)
        let width = split ? CGFloat(count) * pieceSize + CGFloat(count - 1) * spacing : size
        let height = split ? pieceSize + 14 : size
        return ZStack {
            ForEach(Array(members.enumerated()), id: \.element.id) { index, member in
                let slice = 360.0 / Double(count)
                let start = -90 + slice * Double(index)
                let middle = start + slice / 2
                let x = split ? (CGFloat(index) - CGFloat(count - 1) / 2) * (pieceSize + spacing) : 0
                VStack(spacing: 2) {
                    TendBlob(look: member.look, mood: member.state.mood, size: base, phase: member.look.hue, live: false)
                        .mask(Wedge(start: split ? middle - 180 : start, end: split ? middle + 180 : start + slice))
                        .scaleEffect((split ? pieceSize : size) / base)
                        .frame(width: split ? pieceSize : size, height: split ? pieceSize : size)
                        .overlay {
                            if split, member.id == selected {
                                Circle().stroke(Theme.tint(member.look), lineWidth: 2).padding(-3)
                            }
                        }
                        .overlay(alignment: .topTrailing) {
                            if split, member.state == .needsYou {
                                Circle().fill(Color.orange).frame(width: 7, height: 7)
                            }
                        }
                    if split {
                        Text("@\(member.handle)")
                            .font(.system(size: 9, weight: member.id == selected ? .bold : .medium, design: .rounded))
                            .foregroundStyle(member.id == selected ? Theme.tint(member.look) : .secondary)
                            .lineLimit(1)
                            .frame(width: pieceSize + spacing)
                            .transition(.opacity)
                    }
                }
                .offset(x: x)
                .contentShape(Rectangle())
                .onTapGesture { onPick?(member.id) }
                .accessibilityElement(children: .ignore)
                .accessibilityLabel("@\(member.handle), \(member.state.label)")
                .accessibilityAddTraits(member.id == selected ? [.isButton, .isSelected] : .isButton)
                .accessibilityAction { onPick?(member.id) }
            }
            // The cuts between slices, while it is one character.
            Seams(count: count)
                .stroke(Theme.paper, lineWidth: max(1, size * 0.035))
                .frame(width: size * 0.92, height: size * 0.92)
                .opacity(split ? 0 : 1)
                .allowsHitTesting(false)
            if showsCount, crew.members.count > Self.most, !split {
                Text("+\(crew.members.count - Self.most)")
                    .font(.system(size: 8, weight: .heavy, design: .rounded))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 3)
                    .background(Color.secondary, in: Capsule())
                    .offset(x: size * 0.4, y: size * 0.4)
            }
        }
        .frame(width: width, height: height, alignment: split ? .top : .center)
        .accessibilityElement(children: split ? .contain : .ignore)
        .accessibilityLabel(String(localized: "\(crew.name), \(crew.members.count) helpers"))
        // Together, it opens up to pick (the composer's picker), when it can.
        .accessibilityAddTraits(!split && onPick != nil ? .isButton : [])
        .accessibilityAction {
            if !split, let first = members.first { onPick?(first.id) }
        }
    }
}

/// A slice of a disc large enough to cover the square it is drawn in;
/// grows to the whole disc as its angles open to 360°.
struct Wedge: Shape {
    var start: Double
    var end: Double

    var animatableData: AnimatablePair<Double, Double> {
        get { AnimatablePair(start, end) }
        set { start = newValue.first; end = newValue.second }
    }

    func path(in rect: CGRect) -> Path {
        let center = CGPoint(x: rect.midX, y: rect.midY)
        let radius = hypot(rect.width, rect.height)
        var path = Path()
        if end - start >= 359.5 {
            path.addRect(rect.insetBy(dx: -rect.width, dy: -rect.height))
            return path
        }
        path.move(to: center)
        path.addArc(center: center, radius: radius, startAngle: .degrees(start), endAngle: .degrees(end), clockwise: false)
        path.closeSubpath()
        return path
    }
}

/// Lines from the middle out, between the slices.
private struct Seams: Shape {
    let count: Int

    func path(in rect: CGRect) -> Path {
        var path = Path()
        guard count > 1 else { return path }
        let center = CGPoint(x: rect.midX, y: rect.midY)
        let radius = min(rect.width, rect.height) / 2
        for index in 0..<count {
            let angle = Angle.degrees(-90 + 360.0 / Double(count) * Double(index)).radians
            path.move(to: center)
            path.addLine(to: CGPoint(x: center.x + cos(angle) * radius, y: center.y + sin(angle) * radius))
        }
        return path
    }
}
