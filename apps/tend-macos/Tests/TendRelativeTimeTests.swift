import Foundation
import Testing
@testable import Tend

@Test("a relative time counts from the given now, and names no seconds")
func relativeTimeText() {
    let now = Date(timeIntervalSince1970: 1_800_000_000)
    func text(_ seconds: TimeInterval, _ locale: String = "en_US") -> String {
        TendRelativeTime.text(now.addingTimeInterval(seconds), now: now, locale: Locale(identifier: locale))
    }
    #expect(text(0) == "now")
    #expect(text(-59) == "now")
    #expect(text(20) == "now")
    #expect(text(-60) == "1 min. ago")
    #expect(text(-7_200) == "2 hr. ago")
    #expect(text(0, "ko_KR") == "지금")
    #expect(text(-300, "ko_KR").contains("5분"))
}
