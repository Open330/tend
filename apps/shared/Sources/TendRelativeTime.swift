import SwiftUI

/// "5 min. ago" that stays true while it is on screen. A plain relative
/// `Text` is worked out once, so a card that did not change kept the "in 0
/// sec." it was first drawn with.
struct TendRelativeTime: View {
    @Environment(\.locale) private var locale
    private let date: Date

    init(_ date: Date) { self.date = date }

    var body: some View {
        TimelineView(.everyMinute) { context in
            // The first entry is the start of the current minute.
            Text(verbatim: Self.text(date, now: max(context.date, .now), locale: locale))
        }
    }

    /// Redrawn once a minute, so it names no seconds: "now" within a minute
    /// either way, which also covers a host whose clock runs a little ahead.
    static func text(_ date: Date, now: Date, locale: Locale) -> String {
        let formatter = RelativeDateTimeFormatter()
        formatter.locale = locale
        formatter.unitsStyle = .short
        let interval = date.timeIntervalSince(now)
        guard abs(interval) >= 60 else {
            formatter.dateTimeStyle = .named
            return formatter.localizedString(fromTimeInterval: 0)
        }
        formatter.dateTimeStyle = .numeric
        return formatter.localizedString(fromTimeInterval: interval)
    }
}
