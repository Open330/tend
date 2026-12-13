// Tend's small notes about many helpers at once read as one line: a
// computer going away is "Lost touch with rtzr · 15 helpers will catch up",
// not fifteen notes in a row. Worked out from the room's messages once
// per change (NoteRuns.Memo), never per redraw.
import Foundation

/// One row of a conversation: a message, or a run of like notes.
enum ChatRow: Identifiable, Equatable, Sendable {
    case message(ChatMessage)
    case notes(NoteRun)

    var id: String {
        switch self {
        case .message(let message): message.id
        case .notes(let run): run.id
        }
    }
}

/// Notes from Tend that say the same thing about different helpers, one
/// after another.
struct NoteRun: Identifiable, Equatable, Sendable {
    enum Kind: Hashable, Sendable {
        /// "Lost touch with <host>; @x will catch up when it's back."
        case lostTouch(host: String)
        /// "@x wrapped up and left."
        case wrappedUp
        /// A helper waits with nothing more to say than that it waits
        /// ("Claude is waiting for your input"): no question, no options.
        case waiting
    }

    let kind: Kind
    /// Two or more, in the order they were said.
    let messages: [ChatMessage]

    /// Its first note's: the row keeps its place as more notes join it.
    var id: String { "run-\(messages[0].id)" }
    var at: Date { messages[messages.count - 1].at }
    /// The helpers it is about, as their handles were when it was said.
    var handles: [String] {
        messages.compactMap { message in
            switch message.line {
            case .lostTouch(_, let handle), .wrappedUp(let handle): handle
            default: nil
            }
        }
    }
    var helperIDs: [String] { messages.compactMap(\.thread) }
    /// Whether it holds this message (the first unread one, say).
    func contains(_ id: String) -> Bool { messages.contains { $0.id == id } }

    /// The run in one line, in the app's current language.
    var text: String {
        switch kind {
        case .lostTouch(let host): String(localized: "Lost touch with \(host) · \(messages.count) helpers will catch up when it's back.")
        case .wrappedUp: String(localized: "\(messages.count) helpers wrapped up and left.")
        case .waiting: String(localized: "\(messages.count) helpers are waiting for your input.")
        }
    }
}

enum NoteRuns {
    /// Notes further apart than this start a run of their own.
    static let gap: TimeInterval = 3600

    /// What makes a note alike with others; nil for anything else.
    static func kind(of message: ChatMessage) -> NoteRun.Kind? {
        if case .helper = message.author, case .question(let options) = message.kind {
            // A real question, or one with options to pick, keeps its card.
            guard options.isEmpty, message.answered == nil, message.attachments.isEmpty else { return nil }
            return message.line == .needYou || isBareWait(message.text) ? .waiting : nil
        }
        guard message.author == .tend, message.kind == .note else { return nil }
        switch message.line {
        case .lostTouch(let host, _): return .lostTouch(host: host)
        case .wrappedUp: return .wrappedUp
        default: return nil
        }
    }

    /// "Claude is waiting for your input" and the like: the agent's own
    /// notice that it stopped, which says nothing a row per helper adds to.
    static func isBareWait(_ text: String) -> Bool {
        let line = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard line.count <= 60, !line.contains("\n") else { return false }
        return line.range(of: #"^[\w .-]{1,24} is waiting for your input[.!]?$"#, options: [.regularExpression, .caseInsensitive]) != nil
    }

    /// The messages as rows: two or more like notes in a row become one.
    /// A helper already in the run (it came back and went again) starts
    /// a new run, so a run counts helpers, each once, and the reconnect
    /// stays in the history.
    static func rows(_ messages: [ChatMessage]) -> [ChatRow] {
        var rows: [ChatRow] = []
        rows.reserveCapacity(messages.count)
        var run: [ChatMessage] = []
        var runKind: NoteRun.Kind?
        var runHelpers: Set<String> = []

        func flush() {
            if run.count > 1, let runKind {
                rows.append(.notes(NoteRun(kind: runKind, messages: run)))
            } else if let one = run.first {
                rows.append(.message(one))
            }
            run.removeAll(keepingCapacity: true)
            runHelpers.removeAll(keepingCapacity: true)
            runKind = nil
        }

        for message in messages {
            let kind = kind(of: message)
            let helper = message.thread ?? message.id
            if let kind, kind == runKind, let last = run.last, message.at.timeIntervalSince(last.at) <= gap,
               !runHelpers.contains(helper) {
                run.append(message)
                runHelpers.insert(helper)
                continue
            }
            flush()
            if let kind {
                run = [message]
                runHelpers = [helper]
                runKind = kind
            } else {
                rows.append(.message(message))
            }
        }
        flush()
        return rows
    }

    /// Rows for the last messages asked about: the same array (Tend's
    /// room keeps one until a message changes) gives the same rows
    /// without another pass. Held by a view; changing it redraws nothing.
    final class Memo {
        private var input: [ChatMessage] = []
        private var output: [ChatRow] = []

        func rows(_ messages: [ChatMessage]) -> [ChatRow] {
            // Arrays sharing storage compare equal at once.
            if messages == input { return output }
            input = messages
            output = NoteRuns.rows(messages)
            return output
        }
    }
}
