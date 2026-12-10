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
    var lastPrompt: String?
    var lastResponse: String?
    var lastResponseAt: Date?
    var since: Date?
    /// Its handle in the chat, unique among the helpers shown.
    var handle: String
    /// Set from Settings (or the avatar style); otherwise from its id.
    var styledLook: BlobLook?

    var id: String { "\(host)/\(sessionID)" }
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

struct ChatMessage: Identifiable, Hashable, Sendable, Codable {
    enum Kind: Hashable, Sendable, Codable {
        case text
        /// A helper asks you something; answer with a reply.
        case question(options: [String])
        /// Tend asks where a new task should run.
        case chooseWhere(request: String, computers: [String])
        /// Then, when that computer has several, which project.
        case chooseProject(request: String, computer: String, projects: [String])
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
}

extension String {
    var firstLine: String? {
        split(separator: "\n", omittingEmptySubsequences: true)
            .lazy
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { !$0.isEmpty }
    }
}
