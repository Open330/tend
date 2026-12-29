// A review item as tendd sends it (`review_list`, the decision queue).
// Shared by Tend for Mac and the iOS app.
import Foundation

// MARK: - Review items (explicit requests)

enum TendReviewDisposition: String, Sendable {
    case accepted, returned, withdrawn
    case acceptIncomplete = "accept_without_complete_patch"
}

/// An explicit request that one result be looked at (`tend review`).
struct TendReviewItem: Decodable, Hashable, Identifiable, Sendable {
    struct Target: Decodable, Hashable, Sendable {
        let kind: String
        let provider: String?
        let sessionID: String?
        let workspace: String?
        let work: String?
        let alias: String?
        let requestID: String?

        enum CodingKeys: String, CodingKey {
            case kind, provider, workspace, work, alias
            case sessionID = "session_id"
            case requestID = "request_id"
        }

        var text: String {
            switch kind {
            case "work":
                let base = [workspace, work].compactMap { $0 }.joined(separator: "/")
                return alias.map { "\(base) · \($0)" } ?? base
            case "session":
                return [provider, sessionID.map { String($0.prefix(8)) }].compactMap { $0 }.joined(separator: " ")
            default:
                return requestID ?? kind
            }
        }
    }

    struct Actor: Decodable, Hashable, Sendable {
        let kind: String
        let label: String?
    }

    let id: String
    let target: Target
    let generation: UInt64
    let summary: String
    let anchor: String?
    let requestedAt: String?
    let requestedBy: Actor
    /// What the asker wants decided (`review_decision_v1`); nil from an
    /// older daemon or when they gave none.
    var decision: TendDecision? = nil
    /// Set once someone decided the item (`decision_history`).
    var disposition: Disposition? = nil
    var idempotencyKey: String? = nil
    /// What tendd ran itself (the Work's declared checks) before the item
    /// reached the person; nil when it ran nothing.
    var verification: TendVerification? = nil
    var patchIncomplete: String? = nil
    /// What accepting this result did to its task (`work_accept_done_v1`):
    /// nil from an older daemon or for a result that names no task.
    var workClose: WorkClose? = nil

    /// The session that filed a result tendd tied to a launched task: its
    /// target then names the task, not the session.
    var boundByLaunch: LaunchBinding? = nil

    /// The agent session that filed it, when the item says which.
    var filedBySession: String? { target.sessionID ?? boundByLaunch?.sessionID }

    struct LaunchBinding: Decodable, Hashable, Sendable {
        let sessionID: String?

        enum CodingKeys: String, CodingKey { case sessionID = "session_id" }
    }

    struct WorkClose: Decodable, Hashable, Sendable {
        /// `pending`, `done` or `left_open`.
        let state: String
        let reason: String?

        var isDone: Bool { state == "done" }
    }

    struct Disposition: Decodable, Hashable, Sendable {
        let kind: String
        let by: Actor
        let at: String
        let note: String?
        /// The patch Accept bound on the owning host: nil from an older
        /// daemon, for a decision other than Accept, or one with no task.
        var acceptedPatch: AcceptedPatch? = nil

        enum CodingKeys: String, CodingKey {
            case kind, by, at, note
            case acceptedPatch = "accepted_patch"
        }

        init(kind: String, by: Actor, at: String, note: String?, acceptedPatch: AcceptedPatch? = nil) {
            self.kind = kind
            self.by = by
            self.at = at
            self.note = note
            self.acceptedPatch = acceptedPatch
        }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            kind = try values.decode(String.self, forKey: .kind)
            by = try values.decode(Actor.self, forKey: .by)
            at = try values.decode(String.self, forKey: .at)
            note = try values.decodeIfPresent(String.self, forKey: .note)
            // A binding this app cannot read leaves the decision readable.
            acceptedPatch = try? values.decodeIfPresent(AcceptedPatch.self, forKey: .acceptedPatch)
        }
    }

    /// What Accept bound (`accepted_patch`): the filed patch's digest and the
    /// result generation, or, without a complete patch, the reason given.
    struct AcceptedPatch: Decodable, Hashable, Sendable {
        var digest: String?
        var generation: UInt64?
        var incomplete: String?

        /// "Patch ab12cd34ef56 · result 2" for the finish row; nil when
        /// nothing was bound.
        var shortLabel: String? {
            if let digest, !digest.isEmpty {
                let short = String(digest.prefix(12))
                return generation.map { String(localized: "Patch \(short) · result \($0)") }
                    ?? String(localized: "Patch \(short)")
            }
            if incomplete != nil {
                return String(localized: "Accepted without a complete patch")
            }
            return nil
        }
    }

    enum CodingKeys: String, CodingKey {
        case id, target, generation, summary, anchor, decision, disposition, verification
        case patchIncomplete = "patch_incomplete"
        case workClose = "work_close"
        case boundByLaunch = "bound_by_launch"
        case requestedAt = "requested_at"
        case requestedBy = "requested_by"
        case idempotencyKey = "idempotency_key"
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        id = try values.decode(String.self, forKey: .id)
        target = try values.decode(Target.self, forKey: .target)
        generation = try values.decode(UInt64.self, forKey: .generation)
        summary = try values.decode(String.self, forKey: .summary)
        anchor = try values.decodeIfPresent(String.self, forKey: .anchor)
        requestedAt = try values.decodeIfPresent(String.self, forKey: .requestedAt)
        requestedBy = try values.decode(Actor.self, forKey: .requestedBy)
        decision = try values.decodeIfPresent(TendDecision.self, forKey: .decision)
        disposition = try values.decodeIfPresent(Disposition.self, forKey: .disposition)
        idempotencyKey = try values.decodeIfPresent(String.self, forKey: .idempotencyKey)
        // A verification record this app cannot read leaves the item
        // visible, without its checks.
        verification = (try? values.decodeIfPresent(TendLenient<TendVerification>.self, forKey: .verification))?.value
        patchIncomplete = try? values.decodeIfPresent(String.self, forKey: .patchIncomplete)
        workClose = try? values.decodeIfPresent(WorkClose.self, forKey: .workClose)
        boundByLaunch = try? values.decodeIfPresent(LaunchBinding.self, forKey: .boundByLaunch)
    }

    /// A Home action stored in the legacy review format. Its key distinguishes
    /// an acknowledgement or a pane reply from a result decision.
    enum HomeAction: Equatable, Sendable {
        case looksGood, sentBack, answered

        static let reviewedPrefix = "home:"
        static let feedbackPrefix = "home-sendback:"
        static let answerPrefix = "home-answer:"

        static func of(key: String?) -> Self? {
            guard let key else { return nil }
            if key.hasPrefix(Self.reviewedPrefix) { return .looksGood }
            if key.hasPrefix(Self.feedbackPrefix) { return .sentBack }
            if key.hasPrefix(Self.answerPrefix) { return .answered }
            return nil
        }
    }

    var homeAction: HomeAction? {
        if disposition?.kind == "withdrawn", disposition?.note == "Marked reviewed in Older." {
            return .looksGood
        }
        return HomeAction.of(key: idempotencyKey)
    }

    /// Who asked, as they declared it (not verified).
    var askedBy: String {
        let who = requestedBy.label ?? (requestedBy.kind == "agent" ? String(localized: "an agent") : String(localized: "a person"))
        return String(localized: "Asked by \(who)")
    }
}

