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
    static func kind(of message: ChatMessage, foldWaiting: Bool = false) -> NoteRun.Kind? {
        if case .helper = message.author, case .question(let options) = message.kind {
            // Only Tend's room folds them: it has a room to send each to.
            guard foldWaiting else { return nil }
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

    /// The agents' own notices that they stopped, word for word: they say
    /// nothing a row per helper adds to. Anything else keeps its card.
    static let bareWaits: Set<String> = [
        "claude is waiting for your input",
        "codex is waiting for your input",
        "gemini is waiting for your input",
    ]

    static func isBareWait(_ text: String) -> Bool {
        var line = text.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if line.hasSuffix(".") || line.hasSuffix("!") { line.removeLast() }
        return bareWaits.contains(line)
    }

    /// The messages as rows: two or more like notes in a row become one.
    /// A helper already in the run (it came back and went again) starts
    /// a new run, so a run counts helpers, each once, and the reconnect
    /// stays in the history.
    /// `foldWaiting` (Tend's room) also folds helpers that only say they
    /// wait, but only before `unreadFrom` and `unreadNow` (the first
    /// unread now, which may be later than the line drawn when the room
    /// opened): a wait you have not seen keeps its card. `unreadFrom` also
    /// starts a run of its own, so the "new" line above a run never covers
    /// notes already read.
    static func rows(_ messages: [ChatMessage], foldWaiting: Bool = false, unreadFrom: String? = nil, unreadNow: String? = nil) -> [ChatRow] {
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

        var unseen = false
        for message in messages {
            if message.id == unreadFrom || message.id == unreadNow { unseen = true }
            let kind = kind(of: message, foldWaiting: foldWaiting && !unseen)
            let helper = message.thread ?? message.id
            if let kind, kind == runKind, message.id != unreadFrom, let last = run.last, message.at.timeIntervalSince(last.at) <= gap,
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
        private let foldWaiting: Bool
        private var input: [ChatMessage] = []
        private var unread: String?
        private var unreadNow: String?
        private var output: [ChatRow] = []

        init(foldWaiting: Bool = false) { self.foldWaiting = foldWaiting }

        func rows(_ messages: [ChatMessage], unreadFrom: String? = nil, unreadNow: String? = nil) -> [ChatRow] {
            // Arrays sharing storage compare equal at once.
            if messages == input, unreadFrom == unread, unreadNow == self.unreadNow { return output }
            input = messages
            unread = unreadFrom
            self.unreadNow = unreadNow
            output = NoteRuns.rows(messages, foldWaiting: foldWaiting, unreadFrom: unreadFrom, unreadNow: unreadNow)
            return output
        }
    }
}
