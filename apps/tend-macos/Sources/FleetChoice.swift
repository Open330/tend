// A choice dialog on an agent's screen, read so Home can show the question
// and let the person pick an option without opening the pane.
import Foundation

struct FleetChoiceDialog: Equatable, Sendable {
    struct Option: Equatable, Sendable, Identifiable {
        let number: Int
        let label: String
        /// The indented lines under the option, joined.
        let detail: String?
        /// nil for a single-choice row; otherwise the checkbox on screen.
        var isChecked: Bool? = nil
        var id: Int { number }

        var definition: Self { Self(number: number, label: label, detail: detail) }

        /// Claude's "Type something." / "Other": picking it opens a field
        /// for the person's own words.
        var takesText: Bool {
            let lower = label.lowercased()
            return lower.hasPrefix("type something") || lower == "other" || lower.hasPrefix("type here")
        }
    }

    let question: String
    let options: [Option]
    /// The option the dialog's cursor is on.
    var selected: Int?
    /// Everything on the screen but the key hints and the cursor, uncut:
    /// what a permission is about can be anywhere in it.
    var request: Request?
    /// The dialog's own key hints, and nothing else, follow the options: it
    /// is what the keys go to, not a dialog the agent quoted.
    var endsInHints = false

    var isMultipleSelection: Bool { options.contains { $0.isChecked != nil } }
    var checkedNumbers: Set<Int> { Set(options.filter { $0.isChecked == true }.map(\.number)) }

    func isSameQuestion(as other: Self) -> Bool {
        question == other.question && isMultipleSelection == other.isMultipleSelection
            && options.map(\.definition) == other.options.map(\.definition)
    }

    /// A permission's whole screen: the lines above its options, the lines of
    /// the options, and how many lines there are from the first option on.
    struct Request: Equatable, Sendable {
        let above: [String]
        let options: [String]
        let height: Int

        /// Byte for byte: Swift calls a Greek question mark and a semicolon
        /// equal, a shell does not.
        static func == (one: Self, two: Self) -> Bool {
            one.height == two.height && same(one.above, two.above) && same(one.options, two.options)
        }

        private static func same(_ one: some Collection<String>, _ two: some Collection<String>) -> Bool {
            one.count == two.count && zip(one, two).allSatisfy { $0.utf8.elementsEqual($1.utf8) }
        }

        /// `other` is this one after Tend's own arrow keys moved the cursor.
        func isMoved(to other: Self) -> Bool {
            // The option under the cursor may wrap into more lines, which
            // scrolls as many off the top of a full pane.
            let gone = above.count - other.above.count
            guard gone > 0 ? gone <= other.height - height : -gone <= max(0, height - other.height) else { return false }
            let shared = min(above.count, other.above.count)
            return Self.same(above.suffix(shared), other.above.suffix(shared)) && Self.wrapsAlike(options, other.options)
        }

        /// The same text, broken into lines anywhere: a break stands for a
        /// space or for nothing, and any other space counts.
        private static func wrapsAlike(_ one: [String], _ two: [String]) -> Bool {
            let a = Array(one.joined(separator: "\n").unicodeScalars), b = Array(two.joined(separator: "\n").unicodeScalars)
            var i = 0, j = 0
            while i < a.count, j < b.count {
                if a[i] == b[j] {
                    i += 1
                    j += 1
                } else if a[i] == "\n" {
                    i += 1
                    if b[j] == " " { j += 1 }
                } else if b[j] == "\n" {
                    j += 1
                    if a[i] == " " { i += 1 }
                } else {
                    return false
                }
            }
            return i == a.count && j == b.count
        }
    }

    /// The same permission request: nothing on the screen but the key hints
    /// differs. Only when Tend moved the cursor itself, moments ago, may the
    /// cursor be elsewhere and lines be broken or scrolled another way.
    func isSameRequest(as other: Self, moved: Bool = false) -> Bool {
        guard let request, let theirs = other.request else { return false }
        return (moved ? request.isMoved(to: theirs) : request == theirs && selected == other.selected) && isMultipleSelection == other.isMultipleSelection
            && endsInHints && other.endsInHints
    }

    /// Reconcile the fresh screen's checks with the local draft, then submit.
    /// The entire plan is sent in one request, never on checkbox clicks.
    func keys(selecting numbers: Set<Int>) -> [String]? {
        let selectable = Set(options.filter { $0.isChecked != nil }.map(\.number))
        guard isMultipleSelection, let selected, !numbers.isEmpty,
              numbers.isSubset(of: selectable) else { return nil }
        let changes = checkedNumbers.symmetricDifference(numbers).sorted()
        func plan(_ order: [Int]) -> [String] {
            var cursor = selected
            var keys: [String] = []
            for number in order {
                let steps = number - cursor
                keys += Array(repeating: steps > 0 ? "down" : "up", count: abs(steps))
                keys.append("space")
                cursor = number
            }
            return keys + ["enter"]
        }
        let forward = plan(changes), backward = plan(Array(changes.reversed()))
        return forward.count <= backward.count ? forward : backward
    }

    /// Keys that move the cursor from where it is to `number`: arrows only,
    /// so nothing is typed into the dialog. Nil when the cursor is unknown.
    func moves(to number: Int) -> [String]? {
        guard let selected, options.contains(where: { $0.number == number }) else { return nil }
        let steps = number - selected
        return Array(repeating: steps > 0 ? "down" : "up", count: abs(steps))
    }

    /// The question and options of the newest numbered choice on `screen`:
    /// a block of `N. label` rows (one of them selected with ❯ › or >),
    /// numbered 1, 2, 3… with any indented detail lines between them, and
    /// the text above the first row up to a rule or a blank-line gap.
    /// Nil unless that shape is there.
    static func parse(_ screen: String) -> FleetChoiceDialog? {
        let lines = FleetQuickLookText.plain(screen, lines: 60).components(separatedBy: "\n")
            .map(leftColumn)
            .map { line in line.trimmingCharacters(in: CharacterSet(charactersIn: "│ ")).isEmpty ? "" : line }
        // The last option row, then walk up to option 1.
        guard let lastRow = lines.indices.last(where: { optionRow(lines[$0]) != nil }) else { return nil }
        var rows: [(index: Int, number: Int, label: String, checked: Bool?)] = []
        var cursors: [Int] = []
        var index = lastRow
        while index >= 0 {
            if let row = optionRow(lines[index]) {
                rows.insert((index, row.number, row.label, row.checked), at: 0)
                if isSelected(lines[index]) { cursors.append(row.number) }
                if row.number == 1 { break }
            } else if isRule(lines[index]) {
                // Claude sets "Chat about this" apart below a rule.
            } else if !isDetail(lines[index]) {
                return nil
            }
            index -= 1
        }
        guard let first = rows.first, first.number == 1,
              rows.map(\.number) == Array(1...rows.count) else { return nil }
        // Exactly one cursor, or nobody can tell which option Enter takes.
        let selected = cursors.count == 1 ? cursors[0] : nil
        var options: [Option] = []
        for (offset, row) in rows.enumerated() {
            let end = offset + 1 < rows.count ? rows[offset + 1].index : min(lines.count, row.index + 4)
            let detail = lines[(row.index + 1)..<end]
                .filter { isDetail($0) && !isRule($0) }
                .map { $0.trimmingCharacters(in: CharacterSet(charactersIn: "│ ")) }
                .filter { !$0.isEmpty }
                .joined(separator: " ")
            options.append(Option(number: row.number, label: row.label, detail: detail.isEmpty ? nil : detail, isChecked: row.checked))
        }
        // The question: text above option 1, up to a rule, a ☐ title (kept)
        // or two blank lines.
        var question: [String] = []
        var blanks = 0
        var cursor = first.index - 1
        while cursor >= 0, question.count < 12 {
            let line = lines[cursor].trimmingCharacters(in: CharacterSet(charactersIn: "│ "))
            if line.hasPrefix("─") || line.hasPrefix("╭") || line.hasPrefix("┌") { break }
            if line.isEmpty {
                blanks += 1
                if blanks >= 2 { break }
                cursor -= 1
                continue
            }
            blanks = 0
            question.insert(line, at: 0)
            if line.hasPrefix("☐") || line.hasPrefix("☒") { break }
            cursor -= 1
        }
        let text = question.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }
        let below = lines[(lastRow + 1)...].drop { !$0.isEmpty && isDetail($0) }
            .map { $0.trimmingCharacters(in: CharacterSet(charactersIn: "│╰╯─ ")).lowercased() }
            .filter { !$0.isEmpty }
        let hints = below.count <= 2 && isHints(below.joined(separator: " "))
        return FleetChoiceDialog(question: text, options: options, selected: selected,
                                 request: request(screen), endsInHints: hints)
    }

    /// Exactly the key hints Claude and Codex end a permission with ("Esc to
    /// cancel · Tab to amend", "Press enter to confirm or esc to cancel"):
    /// a prompt that merely names a key is another program's.
    private static func isHints(_ text: String) -> Bool {
        let hint = "(?:enter to (?:confirm|select)|esc to (?:cancel|go back)|tab to amend|ctrl\\+e to explain|(?:↑/↓|tab/arrow keys) to navigate)"
        return text.range(of: "^(?:press )?\(hint)(?:(?: · | or )\(hint))*$", options: .regularExpression) != nil
            && text.contains("esc to ")
    }

    /// `screen` as a request, without what changes while the same one waits:
    /// the cursor, the key hints, and Claude's blinking mark before a
    /// running tool.
    private static func request(_ screen: String) -> Request? {
        var lines = FleetQuickLookText.plain(screen, lines: .max).components(separatedBy: "\n")
        let own = lines.map(leftColumn)
        guard let first = own.lastIndex(where: { optionRow($0)?.number == 1 }),
              let last = own.lastIndex(where: { optionRow($0) != nil }), first <= last else { return nil }
        for index in first...last where optionRow(own[index]) != nil && isSelected(own[index]) {
            if let cursor = lines[index].firstIndex(where: { "❯›>".contains($0) }) {
                lines[index].replaceSubrange(cursor...cursor, with: " ")
            }
        }
        for index in 0..<first {
            if let mark = lines[index].first, "●⏺".contains(mark) { lines[index].replaceSubrange(...lines[index].startIndex, with: " ") }
        }
        let end = own[(last + 1)...].firstIndex { $0.isEmpty || !isDetail($0) } ?? own.endIndex
        return Request(above: Array(lines[..<first]), options: lines[first..<end].map { $0.trimmingCharacters(in: .whitespaces) },
                       height: lines.count - first)
    }

    /// The dialog `screen` waits in now: nil when an empty or waiting input
    /// field is below the last option, which makes the options part of what
    /// the agent already said.
    static func open(_ screen: String) -> FleetChoiceDialog? {
        blocksWords(screen) ? parse(screen) : nil
    }

    /// Whether words typed at `screen` could land in a choice: it shows
    /// numbered options with no input field below them. Stricter than
    /// `parse`, which also needs a question and a full run of numbers.
    static func blocksWords(_ screen: String) -> Bool {
        let lines = FleetQuickLookText.plain(screen, lines: 60).components(separatedBy: "\n").map(leftColumn)
        guard let last = lines.indices.last(where: { optionRow(lines[$0]) != nil }) else { return false }
        return !lines.indices.contains { $0 > last && isInputField(lines, at: $0) }
    }

    /// Claude's `❯` between two rules, Codex's `›` after a blank line, or a
    /// bare prompt. A cursor on a dialog's own row ("❯ Submit",
    /// "› Add notes") is none.
    private static func isInputField(_ lines: [String], at index: Int) -> Bool {
        func text(_ line: String) -> String { line.trimmingCharacters(in: CharacterSet(charactersIn: "│ \u{A0}")) }
        let line = text(lines[index])
        guard let glyph = line.first, "❯›>".contains(glyph) else { return false }
        let words = line.dropFirst().trimmingCharacters(in: .whitespaces).lowercased()
        if words.isEmpty { return true }
        guard !["submit", "next", "cancel", "chat about", "type something", "type here", "add notes", "other"]
            .contains(where: { words.hasPrefix($0) }), index > 0 else { return false }
        let above = lines[index - 1]
        return isRule(above) || text(above).hasPrefix("╭") || (glyph == "›" && text(above).isEmpty)
    }

    private static func optionRow(_ line: String) -> (number: Int, label: String, checked: Bool?)? {
        let trimmed = line.trimmingCharacters(in: CharacterSet(charactersIn: "│ "))
        var rest = Substring(trimmed)
        if let first = rest.first, "❯›>".contains(first) { rest = rest.dropFirst().drop(while: { $0 == " " }) }
        let digits = rest.prefix(while: \.isNumber)
        guard !digits.isEmpty, digits.count <= 2, let number = Int(digits) else { return nil }
        rest = rest.dropFirst(digits.count)
        guard rest.first == "." || rest.first == ")" else { return nil }
        var label = rest.dropFirst().trimmingCharacters(in: .whitespaces)
        var checked: Bool?
        for (marker, value) in [("[ ]", false), ("[x]", true), ("[X]", true), ("[✓]", true), ("[✔]", true), ("☐", false), ("☑", true), ("☒", true)] {
            if label.hasPrefix(marker) {
                checked = value
                label = String(label.dropFirst(marker.count)).trimmingCharacters(in: .whitespaces)
                break
            }
        }
        return label.isEmpty ? nil : (number, label, checked)
    }

    /// An option's description: indented text, or a blank line between rows.
    private static func isDetail(_ line: String) -> Bool {
        if line.isEmpty { return true }
        let inner = line.drop(while: { $0 == "│" })
        return inner.hasPrefix("   ") && optionRow(line) == nil && !inner.trimmingCharacters(in: .whitespaces).hasPrefix("─")
    }

    private static func isSelected(_ line: String) -> Bool {
        let trimmed = line.trimmingCharacters(in: CharacterSet(charactersIn: "│ "))
        return trimmed.first.map { "❯›>".contains($0) } ?? false
    }

    private static func isRule(_ line: String) -> Bool {
        let trimmed = line.trimmingCharacters(in: CharacterSet(charactersIn: "│ "))
        return trimmed.count >= 6 && trimmed.allSatisfy { "─━".contains($0) }
    }

    /// The dialog's own column: a TUI that splits the pane draws another
    /// panel after a `│` past a run of spaces; drop that part.
    private static func leftColumn(_ line: String) -> String {
        let body = line.hasPrefix("│") ? String(line.dropFirst()) : line
        guard let split = body.range(of: #"\s{2,}│"#, options: .regularExpression) else { return line }
        return (line.hasPrefix("│") ? "│" : "") + body[..<split.lowerBound]
    }
}
