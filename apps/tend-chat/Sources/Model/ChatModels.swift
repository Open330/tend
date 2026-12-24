// The consumer mental model of Tend Chat:
//
// - **Tend** is the one you talk to. The main chat is your conversation with
//   it: you ask for things, and news from every computer arrives here.
// - A **helper** is one agent session on one of your computers. It has a
//   blob, a short handle (@cache-warmup) and its own thread (a sub chat).
// - **Reply** to a helper's message, or @mention it, and what you write goes
//   to that helper only. @everyone goes to every helper that can take it.
//   Anything else is a new task for Tend to hand out.
//
// Hosts, tmux, panes and session ids stay underneath; a helper shows only
// the computer's name.
import Foundation

/// One of your computers.
struct Computer: Identifiable, Hashable, Sendable, Codable {
    let alias: String
    let online: Bool
    let local: Bool
    var id: String { alias }

    /// What the person reads: "mini" stays "mini"; "local" is "this Mac".
    var displayName: String { local && alias == "local" ? String(localized: "this computer") : alias }
}

enum HelperState: Sendable, Hashable, Codable {
    case working
    case needsYou
    case finished
    case idle
    case offline

    var mood: BlobMood {
        switch self {
        case .working: .working
        case .needsYou: .needsYou
        case .finished: .done
        case .idle: .sleeping
        case .offline: .offline
        }
    }

    var label: String {
        switch self {
        case .working: String(localized: "working")
        case .needsYou: String(localized: "needs you")
        case .finished: String(localized: "finished")
        case .idle: String(localized: "resting")
        case .offline: String(localized: "offline")
        }
    }
}

/// One agent session, as the chat shows it.
struct Helper: Identifiable, Hashable, Sendable, Codable {
    let host: String
    let sessionID: String
    var kind: String
    var title: String
    var project: String?
    var state: HelperState
    /// What it is asking, when it needs you.
    var question: String?
    /// When that question was asked (`awaiting_reply.since`): the same
    /// words asked again are another question. Nil from older dashboards.
    var questionSince: Date? = nil
    var lastPrompt: String?
    var lastResponse: String?
    var lastResponseAt: Date?
    /// The dashboard's own stamp of `lastResponse` (`last_response_at`),
    /// without the idle-time guess in `lastResponseAt`: set only when the
    /// dashboard sends it, so the same text answered again can be told
    /// from the answer already shown. Nil from older dashboards.
    var responseStamp: Date? = nil
    var since: Date?
    /// tend's running summary of the session (`recap`), when it has one.
    var recap: String?
    /// Its handle in the chat, unique among the helpers shown.
    var handle: String
    /// Set from Settings (or the avatar style); otherwise from its id.
    var styledLook: BlobLook?
    /// The tmux session it runs in; helpers in one session share a room.
    var session: String? = nil
    /// Its pane ("%12"): orders the helpers within a room.
    var pane: String? = nil

    var id: String { "\(host)/\(sessionID)" }
    /// Its room: the tmux session on its computer, or itself alone.
    /// Two tmux servers on one computer with a session of the same name
    /// share a room (the device API names sessions, not servers); each
    /// helper in it is still addressed on its own.
    var roomID: String { session.map { "\(host)#\($0)" } ?? id }
    var paneNumber: Int { pane.flatMap { Int($0.drop { !$0.isNumber }) } ?? Int.max }
    var look: BlobLook { styledLook ?? .seeded(id, letter: BlobLook.initial(of: handle)) }
    var maker: String { kind == "claude_code" ? "Claude" : kind == "codex" ? "Codex" : kind.replacingOccurrences(of: "_", with: " ") }
    /// Can take a follow-up now or when it is free.
    var reachable: Bool { state != .offline }
}

/// Who wrote a message.
enum Author: Hashable, Sendable, Codable {
    case me
    case tend
    case helper(String)
}

/// Something a message carries that can be looked at in place.
struct Attachment: Identifiable, Hashable, Sendable, Codable {
    enum Kind: Hashable, Sendable, Codable {
        /// Any web page: a card with its title and picture; opens in place.
        case link(URL)
        /// A picture the agent linked.
        case image(URL)
        /// A pull request: number and repository on the card.
        case pullRequest(URL, repo: String, number: Int)
        /// A shared artifact or document page.
        case artifact(URL)
        /// What the helper's terminal shows now.
        case terminal(helperID: String, text: String, at: Date)
        /// A browser the helper drives: a still of its page.
        case browser(helperID: String, page: URL?, title: String, at: Date)
    }

    let id: String
    let kind: Kind

    init(_ kind: Kind) {
        self.kind = kind
        switch kind {
        case .link(let url), .image(let url), .artifact(let url): id = url.absoluteString
        case .pullRequest(let url, _, _): id = url.absoluteString
        case .terminal(let helper, _, let at): id = "terminal:\(helper):\(at.timeIntervalSince1970)"
        case .browser(let helper, _, _, let at): id = "browser:\(helper):\(at.timeIntervalSince1970)"
        }
    }

    /// Picks the attachments out of a message's text: every web address,
    /// each kind by its shape.
    static func found(in text: String) -> [Attachment] {
        guard let detector = try? NSDataDetector(types: NSTextCheckingResult.CheckingType.link.rawValue) else { return [] }
        var seen = Set<String>()
        var result: [Attachment] = []
        for match in detector.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
            guard let url = match.url, let scheme = url.scheme?.lowercased(), scheme == "https" || scheme == "http" else { continue }
            guard seen.insert(url.absoluteString).inserted else { continue }
            result.append(Attachment(classify(url)))
        }
        return result
    }

    static func classify(_ url: URL) -> Kind {
        let host = url.host()?.lowercased() ?? ""
        let parts = url.pathComponents.filter { $0 != "/" }
        if host == "github.com", parts.count >= 4, parts[2] == "pull", let number = Int(parts[3]) {
            return .pullRequest(url, repo: "\(parts[0])/\(parts[1])", number: number)
        }
        let ext = url.pathExtension.lowercased()
        if ["png", "jpg", "jpeg", "gif", "webp", "heic"].contains(ext) {
            return .image(url)
        }
        if (host == "claude.ai" && parts.contains(where: { $0 == "artifact" || $0 == "public" }))
            || host.hasSuffix("claudeusercontent.com") || host == "gist.github.com" || ext == "pdf" {
            return .artifact(url)
        }
        return .link(url)
    }
}

/// How far a message sent to a helper got.
enum Delivery: Hashable, Sendable, Codable {
    case sending
    /// Waiting for the helper to be free.
    case queued
    case delivered
    case failed(String)

    var label: String {
        switch self {
        case .sending: String(localized: "Sending…")
        case .queued: String(localized: "Waiting until it's free")
        case .delivered: String(localized: "Delivered")
        case .failed(let reason): String(localized: "Not sent: \(reason)")
        }
    }
}

/// Whether the computer took a reply as the person's own command, signed
/// by the dashboard for this paired device
/// (docs/design/paired-device-provenance.md).
struct Provenance: Hashable, Sendable, Codable {
    enum Status: String, Hashable, Sendable, Codable {
        case pending, verified, unverified
    }

    var status: Status
    /// Why it went unverified: `hub_not_trusted`, `host_unsupported`,
    /// `host_did_not_record` or a newer one.
    var reason: String?
    /// The computer the helper runs on.
    var host: String

    init(status: Status, reason: String? = nil, host: String) {
        self.status = status
        self.reason = reason
        self.host = host
    }

    /// From the dashboard's follow-up view; nil when it says nothing (an
    /// older dashboard) or a status this app does not know.
    init?(status: String?, reason: String?, host: String) {
        guard let status, let known = Status(rawValue: status) else { return nil }
        self.init(status: known, reason: reason, host: host)
    }

    /// One quiet line under the message. `hub`: the paired dashboard's name.
    func label(hub: String?) -> String {
        switch status {
        case .pending:
            return String(localized: "Verifying…")
        case .verified:
            if let hub, !hub.isEmpty { return String(localized: "Verified: you, via this device (hub \(hub))") }
            return String(localized: "Verified as you on \(host)")
        case .unverified:
            switch reason {
            case "hub_not_trusted": return String(localized: "Unverified: \(host) doesn't trust this hub yet")
            case "host_unsupported": return String(localized: "Unverified: \(host) needs a newer tend")
            default: return String(localized: "Unverified: \(host) did not confirm it came from you")
            }
        }
    }

    /// What the person can do about it, if anything.
    var hint: String? {
        guard status == .unverified else { return nil }
        switch reason {
        case "hub_not_trusted": return String(localized: "Run `tend fleet trust-hub add` on \(host) to trust this hub.")
        case "host_unsupported": return String(localized: "Update tend on \(host).")
        default: return nil
        }
    }

    /// Several helpers, one entry per recipient (nil: not known, e.g. an
    /// older dashboard or a send that failed): one line for all, the one
    /// that needs a look first. Verified only when every recipient is.
    static func summary(_ all: [Provenance?]) -> Provenance? {
        let known = all.compactMap { $0 }
        if let look = known.first(where: { $0.status == .unverified }) ?? known.first(where: { $0.status == .pending }) {
            return look
        }
        guard !known.isEmpty, known.count == all.count else { return nil }
        return known.first
    }
}

struct ChatMessage: Identifiable, Hashable, Sendable, Codable {
    enum Kind: Hashable, Sendable, Codable {
        case text
        /// A helper asks you something; answer with a reply.
        case question(options: [String])
        /// Tend asks where a new task should run.
        case chooseWhere(request: String, computers: [String])
        /// Then, when that computer has several, which project.
        /// `more`: it has more than these, found by name (nil: a card kept
        /// from before there was a search).
        case chooseProject(request: String, computer: String, projects: [String], more: Bool? = nil)
        /// A line across the chat: what is new since you were last here.
        case divider
        /// A short line from Tend about what happened.
        case note
        /// Tend's answer to "what is everyone doing?": one row per helper.
        case roster(helperIDs: [String])
    }

    let id: String
    let author: Author
    var text: String
    let at: Date
    var kind: Kind = .text
    var attachments: [Attachment] = []
    /// The helper whose thread this belongs to; nil for main-only lines.
    var thread: String?
    /// Helpers it was addressed to (my messages).
    var recipients: [String] = []
    /// The message it answers.
    var replyTo: String?
    /// Shown in the main chat too, not only in the thread.
    var inMain: Bool = true
    /// Per recipient: how far it got (my messages to helpers).
    var delivery: [String: Delivery] = [:]
    /// Set once a question or choice was answered from the card.
    var answered: String?
    /// What Tend said, as meaning (re-read in the current language).
    var line: TendLine?
    /// Mine, to a helper, sent from the main chat: once delivered on its
    /// way, the bubble leaves for that helper's room and a receipt stays.
    var settled: Bool?
    /// Exactly what went to the helpers (address off, files on), so Try
    /// Again sends the same thing.
    var payload: String?
    /// Per recipient: the follow-up's idempotency key, kept until the
    /// dashboard says it failed, so Try Again asks about the same
    /// follow-up (one still waiting on the dashboard) instead of sending
    /// it twice.
    var followupKeys: [String: String]?
    /// Per recipient: whether its computer took it as the person's own
    /// command (nil from an older dashboard or archive).
    var provenance: [String: Provenance]?
    /// The room it was said in, fixed when it arrived: it stays there if
    /// the helper later moves to another session or leaves.
    var room: String?
    /// The order it arrived in, across the whole chat: what you have read
    /// is "up to here" per room (ChatStore.readMarks).
    var seq: Int?

    var isQuestion: Bool { if case .question = kind { true } else { false } }
    /// Tend's "these finished" card: the session news card says it now.
    var isFinishedRoster: Bool {
        if case .roster = kind, author == .tend, id.hasPrefix("finished-") || id.hasPrefix("recent-") { return true }
        return false
    }
}

extension String {
    /// Without markdown marks (**, `, links): for one-line previews.
    var plain: String {
        guard contains(where: { "*_`[#".contains($0) }) else { return self }
        let options = AttributedString.MarkdownParsingOptions(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        return (try? AttributedString(markdown: self, options: options)).map { String($0.characters) } ?? self
    }

    var firstLine: String? {
        split(separator: "\n", omittingEmptySubsequences: true)
            .lazy
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { !$0.isEmpty }
    }
}

/// What Tend (or the app speaking for a helper) says, kept as meaning
/// rather than words, so it reads in whatever language the app is in now,
/// even in a conversation kept from before the language changed.
enum TendLine: Codable, Hashable, Sendable {
    case intro(Int)
    case greeting(helpers: Int, online: Int, computers: Int, working: Int, waiting: Int)
    case recentFinished
    case startingOn(title: String)
    case newInstruction(handle: String, prompt: String)
    case lostTouch(host: String, handle: String)
    case wrappedUp(handle: String)
    case needYou
    case whileAway
    case finishedCount(Int)
    case noComputers
    case whereToRun
    case everyoneBusy
    case status(working: Int, waiting: Int)
    case nobodyWorking
    case whichProject(computer: String)
    case started(work: String, computer: String, project: String)
    case couldNotStart(computer: String, reason: String)

    var text: String {
        switch self {
        case .intro(0): String(localized: "Hi! I'm Tend. 👋")
        case .intro(1): String(localized: "I look after your helpers: the agents working on your computers. Their news comes to this chat.")
        case .intro: String(localized: "Reply to one, @mention a few, or just tell me what you need. Try poking my blob.")
        case .greeting(let helpers, let online, let computers, let working, let waiting):
            if helpers == 0 { String(localized: "No helpers yet. Tell me what to do and I'll find a computer for it.") } else {
                [
                    String(localized: "\(helpers) helpers on \(online) of \(computers) computers."),
                    working > 0 ? String(localized: "\(working) working.") : nil,
                    waiting > 0 ? String(localized: "\(waiting) need you.") : nil,
                ].compactMap { $0 }.joined(separator: " ")
            }
        case .recentFinished: String(localized: "Finished lately:")
        case .startingOn(let title): String(localized: "Starting on: \(title)")
        case .newInstruction(let handle, let prompt): String(localized: "@\(handle) got a new instruction: \(prompt)")
        case .lostTouch(let host, let handle): String(localized: "Lost touch with \(host); @\(handle) will catch up when it's back.")
        case .wrappedUp(let handle): String(localized: "@\(handle) wrapped up and left.")
        case .needYou: String(localized: "I need you. Open my thread to see where I stopped.")
        case .whileAway: String(localized: "While you were away")
        case .finishedCount(let count): String(localized: "\(count) helpers finished. Tap one to see what it did.")
        case .noComputers: String(localized: "None of your computers is reachable right now. I'll keep the request here; try again when one is back.")
        case .whereToRun: String(localized: "Where should I do this?")
        case .everyoneBusy: String(localized: "Everyone is busy or offline. Mention one helper to queue it for them.")
        case .status(let working, let waiting):
            String(localized: "\(working) working") + (waiting > 0 ? String(localized: ", \(waiting) waiting for you") : "") + "."
        case .nobodyWorking: String(localized: "Nobody's working right now.")
        case .whichProject(let computer): String(localized: "Which project on \(computer)?")
        case .started(let work, let computer, let project): String(localized: "Started \(work) on \(computer) in \(project). A helper will show up here in a moment.")
        case .couldNotStart(let computer, let reason): String(localized: "Couldn't start it on \(computer): \(reason)")
        }
    }
}

extension ChatMessage {
    /// A line from Tend (or for a helper), in the app's current language.
    init(id: String, author: Author = .tend, line: TendLine, at: Date, kind: Kind = .note, thread: String? = nil, inMain: Bool = true) {
        self.init(id: id, author: author, text: line.text, at: at, kind: kind, thread: thread, inMain: inMain)
        self.line = line
    }

    /// What the message reads now.
    var shown: String { line?.text ?? text }
}
