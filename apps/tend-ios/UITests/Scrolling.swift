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

extension XCUIElement {
    /// Back to the top of this scroll view without pulling past it. A pull
    /// at the top is Pull to refresh, and its spinner keeps the app from
    /// going idle for as long as the server takes, which stalls every
    /// query after it.
    func scrollToTop(steps: Int = 15) {
        guard elementType == .scrollView else { return }
        let content = children(matching: .any).firstMatch
        for _ in 0..<steps {
            guard exists, content.exists else { return }
            let above = frame.minY - content.frame.minY
            // A very short drag can register as a tap and open the card under
            // the finger. The first row is already in view at this distance.
            if above < 24 { return }
            let start = coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.15))
            start.press(forDuration: 0.05, thenDragTo: start.withOffset(CGVector(dx: 0, dy: min(above, frame.height * 0.6))))
        }
    }
}
