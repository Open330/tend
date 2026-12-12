// Shared look: a white page, soft grey bubbles, rounded type, one accent,
// and each helper's own colour in its room.
import SwiftUI
#if canImport(UIKit)
import UIKit
#else
import AppKit
#endif

enum Theme {
    static let accent = Color(hue: 0.62, saturation: 0.62, brightness: 0.92)
    static let mine = LinearGradient(colors: [Color(hue: 0.60, saturation: 0.62, brightness: 0.96), Color(hue: 0.66, saturation: 0.66, brightness: 0.90)], startPoint: .topLeading, endPoint: .bottomTrailing)

    static var canvas: Color {
        #if canImport(UIKit)
        Color(uiColor: .systemGroupedBackground)
        #else
        Color(nsColor: .windowBackgroundColor)
        #endif
    }

    /// The page itself: plain white (near-black in dark appearance).
    static let paper = Color.adaptive(light: .white, dark: Color(white: 0.06))
    /// Their bubbles: a soft grey on white, a lifted grey in dark.
    static let bubble = Color.adaptive(light: Color(white: 0.952), dark: Color(white: 1).opacity(0.10))
    /// Cards that sit on the page (news, summaries): white with a shadow.
    static let card = Color.adaptive(light: .white, dark: Color(white: 0.11))
    /// Tend's short notes: lighter than a bubble.
    static let note = Color.adaptive(light: Color(white: 0.972), dark: Color(white: 1).opacity(0.05))

    static var hairline: Color { Color.primary.opacity(0.08) }

    static func tint(_ look: BlobLook) -> Color { Color(hue: look.hue, saturation: 0.55, brightness: 0.85) }
    static func wash(_ look: BlobLook) -> Color { Color(hue: look.hue, saturation: 0.25, brightness: 1).opacity(0.35) }
    /// A helper's bubble in its own room: its colour, very light.
    static func roomBubble(_ look: BlobLook) -> Color {
        .adaptive(light: Color(hue: look.hue, saturation: 0.10, brightness: 0.985), dark: Color(hue: look.hue, saturation: 0.35, brightness: 0.30))
    }
    /// Your bubbles in a helper's room: its colour, full.
    static func mine(_ look: BlobLook) -> LinearGradient {
        LinearGradient(colors: [Color(hue: look.hue, saturation: 0.55, brightness: 0.90), Color(hue: look.hue + 0.03, saturation: 0.62, brightness: 0.82)], startPoint: .topLeading, endPoint: .bottomTrailing)
    }
}

private struct RoomLookKey: EnvironmentKey {
    static let defaultValue: BlobLook? = nil
}

extension EnvironmentValues {
    /// Inside a helper's room: that helper's look, which colours bubbles.
    var roomLook: BlobLook? {
        get { self[RoomLookKey.self] }
        set { self[RoomLookKey.self] = newValue }
    }
}

extension Color {
    /// One colour for light appearance, another for dark.
    static func adaptive(light: Color, dark: Color) -> Color {
        #if canImport(UIKit)
        Color(uiColor: UIColor { $0.userInterfaceStyle == .dark ? UIColor(dark) : UIColor(light) })
        #else
        Color(nsColor: NSColor(name: nil) { appearance in
            appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? NSColor(dark) : NSColor(light)
        })
        #endif
    }
}

extension Font {
    static func rounded(_ style: Font.TextStyle, weight: Font.Weight = .regular) -> Font {
        .system(style, design: .rounded, weight: weight)
    }
}

/// "now", "3m", "2h", "Tue".
func shortAge(_ date: Date, now: Date = Date()) -> String {
    let seconds = max(0, now.timeIntervalSince(date))
    if seconds < 60 { return String(localized: "now") }
    if seconds < 3600 { return String(localized: "\(Int(seconds / 60))m", comment: "minutes ago, short") }
    if seconds < 86_400 { return String(localized: "\(Int(seconds / 3600))h", comment: "hours ago, short") }
    return date.formatted(.dateTime.weekday(.abbreviated))
}
