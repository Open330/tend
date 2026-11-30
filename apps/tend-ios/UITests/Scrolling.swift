import XCTest

extension XCUIApplication {
    /// The text, scrolled into view: a lane is a lazy list, so a card below
    /// the fold does not exist until it is scrolled to.
    /// `swiping` is the list to scroll; the iPad's board has a lane per
    /// column, and a swipe on the whole app lands on the middle one.
    func scrolledText(_ label: String, timeout: TimeInterval = 15, swiping: XCUIElement? = nil) -> XCUIElement {
        let text = staticTexts[label].firstMatch
        if text.waitForExistence(timeout: min(timeout, 5)) { return text }
        let end = Date().addingTimeInterval(timeout)
        while !text.exists, Date() < end {
            (swiping ?? self).swipeUp(velocity: .slow)
        }
        return text
    }
}
