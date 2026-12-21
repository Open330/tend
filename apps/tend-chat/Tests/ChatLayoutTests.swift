import Foundation
import Testing
@testable import Tend_Chat

/// The list beside the room as the window's width changes (`ListFold`).
/// iPad's numbers: a 320 pt list and a 380 pt room; the Mac's: 250 and 420
/// (760 with the side panel).
@Suite struct ChatLayoutTests {
    let iPad: CGFloat = 320 + 380

    @Test func narrowingFoldsOnlyBelowWhatBothNeed() {
        #expect(ListFold.decide(width: 678, narrowing: true, need: iPad, hidden: false, foldedHere: false, searching: false) == .fold)
        #expect(ListFold.decide(width: 904, narrowing: true, need: iPad, hidden: false, foldedHere: false, searching: false) == .stay)
        // Widening never folds: a list the person shows in a narrow window stays.
        #expect(ListFold.decide(width: 678, narrowing: false, need: iPad, hidden: false, foldedHere: false, searching: false) == .stay)
        // Before the first measurement there is nothing to go by.
        #expect(ListFold.decide(width: 0, narrowing: true, need: iPad, hidden: false, foldedHere: false, searching: false) == .stay)
    }

    @Test func aSearchKeepsTheList() {
        // Also when the fold waiting for iPad's split view ends while the
        // search goes on (a window turning regular mid-search).
        #expect(ListFold.decide(width: 678, narrowing: true, need: iPad, hidden: false, foldedHere: false, searching: true) == .stay)
    }

    @Test func wordsLeftInTheFieldAreASearch() {
        #expect(ListFold.searching(focused: true, query: ""))
        // The field let go as the window changed: the words still count.
        #expect(ListFold.searching(focused: false, query: "api"))
        #expect(!ListFold.searching(focused: false, query: ""))
    }

    /// A search with words, phone-like; the window turns regular at half
    /// width (the field lets go), Tend's room is picked beside the list,
    /// and the fold waiting for the split view ends: the list stays and so
    /// does the search, as the home goes through it step by step.
    @Test @MainActor func searchSurvivesTurningRegular() {
        var query = "api"
        var focused = true
        // Turning regular: the field may lose focus in the new layout.
        focused = false
        // Tend's room picked for the person keeps what they searched.
        let picked = ListFold.searching(focused: focused, query: query)
        if ListFold.endsSearch(opening: ChatHome.tend, picked: picked) { query = ""; focused = false }
        #expect(query == "api")
        // The fold's wait ends at 678 pt.
        let now = ListFold.decide(
            width: 678, narrowing: 678 < iPad + 40, need: iPad, hidden: false, foldedHere: false,
            searching: ListFold.searching(focused: focused, query: query)
        )
        #expect(now == .stay)
        // After all that the words are still there.
        #expect(query == "api")
    }

    @Test @MainActor func aRoomThePersonOpensEndsTheSearch() {
        #expect(ListFold.endsSearch(opening: "mini#billing-api", picked: false))
        #expect(!ListFold.endsSearch(opening: ChatHome.tend, picked: true))
        #expect(!ListFold.endsSearch(opening: nil, picked: false), "back to the list on a phone")
    }

    @Test func onlyAListFoldedHereComesBack() {
        #expect(ListFold.decide(width: 904, narrowing: false, need: iPad, hidden: true, foldedHere: true, searching: false) == .unfold)
        // Hidden by the person: stays hidden.
        #expect(ListFold.decide(width: 904, narrowing: false, need: iPad, hidden: true, foldedHere: false, searching: false) == .stay)
        // Not yet wide enough to spare: no flapping at the edge.
        #expect(ListFold.decide(width: 760, narrowing: false, need: iPad, hidden: true, foldedHere: true, searching: false) == .stay)
    }

    @Test func macPanelClosingBringsTheListBack() {
        // Folded for the panel at 900 pt; with the panel closed the room
        // needs 420 again, so at the same width the list returns.
        #expect(ListFold.decide(width: 900, narrowing: false, need: 250 + 420, hidden: true, foldedHere: true, searching: false) == .unfold)
        // While the panel is open it would not.
        #expect(ListFold.decide(width: 900, narrowing: false, need: 250 + 760, hidden: true, foldedHere: true, searching: false) == .stay)
        // Too narrow even without it: the list stays folded.
        #expect(ListFold.decide(width: 760, narrowing: false, need: 250 + 420, hidden: true, foldedHere: true, searching: false) == .stay)
    }
}
