// Decisions kept across a relaunch until their receipt is read (C3-C,
// `decision_submission_check_v1` in crates/tend/src/dashboard/decision_check.rs).
//
// Before a keyed answer or result decision is sent, the app writes
// {key, decision id, generation, draft} here, scoped to the pairing (the
// dashboard's address and this device's id). A receipt removes it. When the
// app opens with one still kept, it asks the dashboard what became of that
// key — never sending it again on its own — and says "Recorded earlier" or
// "Still pending — send again". Forgetting the pairing (sign-out, a removed
// device) clears it; a record kept under another pairing is never shown.
//
// The file sits in Application Support, excluded from backups and locked
// with the device (`completeUntilFirstUserAuthentication`).
import Foundation
import SwiftUI

/// One decision saved before it was sent.
struct KeptDecision: Codable, Equatable, Sendable {
    enum Kind: String, Codable, Sendable { case request, review }

    /// The card it was made on (`PendingDecision.id`).
    let card: String
    let kind: Kind
    /// The request id or the review item id.
    let item: String
    /// The Fleet host, nil for the dashboard's own.
    let host: String?
    var hostNode: String?
    let submission: String
    let generation: UInt64?
    /// What the card's key reuse compares (`AppModel.submissionKey`).
    let sent: String
    let title: String
    // What was sent, so Send again sends exactly it.
    var answer: String?
    var declined: Bool?
    /// An approval card's `approval` (`approved` or `declined`); absent
    /// from a record kept by an older app, and for every other question.
    var approval: String?
    var disposition: String?
    var note: String?
    var option: String?
    var startRecovery: Bool?
    let at: Date

    /// The composer text to give back to the card.
    var draft: String? { (answer ?? note)?.nonEmptyDraft }
}

private extension String {
    var nonEmptyDraft: String? { trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : self }
}

/// What a check's receipt means for a kept decision.
struct KeptPlan: Equatable, Sendable {
    enum Notice: String, Sendable { case recorded, pending, changed, elsewhere, gone, unknown }
    let notice: Notice
    /// Still kept: not settled.
    let keep: Bool
    /// Send again may send this same submission, on the person's press.
    let resend: Bool
    /// The draft goes back into the card.
    let draft: Bool

    init(_ receipt: DecisionReceipt?) {
        switch receipt?.state {
        case "recorded", "recorded_earlier":
            (notice, keep, resend, draft) = (.recorded, false, false, false)
        case "answered_elsewhere":
            (notice, keep, resend, draft) = (.elsewhere, false, false, false)
        case "pending":
            (notice, keep, resend, draft) = (.pending, true, true, true)
        case "changed":
            // Read it again first: a new decision, under a new key.
            (notice, keep, resend, draft) = (.changed, false, false, true)
        case "gone":
            (notice, keep, resend, draft) = (.gone, false, false, false)
        default:
            // The host could not say: kept, and only the person's press
            // sends it again (the same key is recorded at most once).
            (notice, keep, resend, draft) = (.unknown, true, true, true)
        }
    }

    func text(_ receipt: DecisionReceipt?) -> String {
        switch notice {
        case .recorded: String(localized: "Recorded earlier")
        case .pending: String(localized: "Still pending — send again")
        case .changed: String(localized: "Changed since you wrote this — read it, then send again")
        case .elsewhere: receipt?.text ?? String(localized: "Answered elsewhere.")
        case .gone: String(localized: "No longer waiting")
        case .unknown: String(localized: "Couldn't confirm — send again if it's still needed")
        }
    }
}

/// What the check on reopen said about one kept decision, atop Your turn.
struct KeptNotice: Identifiable, Equatable, Sendable {
    var id: String { kept.card }
    let kept: KeptDecision
    var text: String
    var ok: Bool
    var resend: Bool
    var recheck = false
    var earlierRecovery = false
}

enum KeptDecisionStore {
    private struct File: Codable {
        let scope: String
        var entries: [KeptDecision]
    }

    /// Older than this, a kept decision is dropped unread.
    static let maxAge: TimeInterval = 14 * 24 * 60 * 60

    #if DEBUG
    /// Tests: where the file goes.
    nonisolated(unsafe) static var directoryOverride: URL?
    #endif

    private static var url: URL? {
        #if DEBUG
        if let directoryOverride { return directoryOverride.appendingPathComponent("kept-decisions.json") }
        #endif
        guard let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first else { return nil }
        return base.appendingPathComponent("Tend", isDirectory: true).appendingPathComponent("kept-decisions.json")
    }

    /// The pairing a record belongs to: the dashboard and this device.
    static func scope(_ pairing: Pairing) -> String {
        "\(pairing.origin.url.absoluteString)\n\(pairing.device.id)"
    }

    /// What is kept for `scope`. A record kept under another pairing, or
    /// one that no longer reads, is removed rather than shown.
    static func load(scope: String, now: Date = Date()) -> [KeptDecision] {
        guard let url, let data = try? Data(contentsOf: url) else { return [] }
        guard let file = try? JSONDecoder().decode(File.self, from: data), file.scope == scope else {
            clear()
            return []
        }
        return file.entries.filter { now.timeIntervalSince($0.at) < maxAge }
    }

    /// Replace what is kept for `scope`; an empty list removes the file.
    @discardableResult
    static func save(scope: String, entries: [KeptDecision]) -> Bool {
        guard let url else { return false }
        if entries.isEmpty {
            clear()
            return true
        }
        guard let data = try? JSONEncoder().encode(File(scope: scope, entries: Array(entries.suffix(50)))) else { return false }
        do {
            var directory = url.deletingLastPathComponent()
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            var values = URLResourceValues()
            values.isExcludedFromBackup = true
            try? directory.setResourceValues(values)
            try data.write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            return true
        } catch {
            return false
        }
    }

    static func clear() {
        guard let url else { return }
        try? FileManager.default.removeItem(at: url)
    }
}


/// What the check on reopen said about each kept decision, atop Your
/// turn: Recorded earlier, or Still pending with Send again. Shown even
/// when the item already left Your turn.
struct KeptNoticesView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if !model.keptNotices.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(model.keptNotices) { notice in
                    InsetBox {
                        Label {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(verbatim: notice.text)
                                    .font(TendType.body.weight(.semibold))
                                Text(verbatim: notice.kept.title)
                                    .font(TendType.meta)
                                    .foregroundStyle(TendInk.secondary)
                                    .lineLimit(2)
                            }
                        } icon: {
                            Image(systemName: notice.ok ? "checkmark.circle.fill" : notice.resend ? "clock.badge.exclamationmark" : "info.circle")
                                .foregroundStyle(notice.ok ? TendPalette.green : notice.resend ? TendPalette.orange : TendInk.secondary)
                        }
                        .accessibilityElement(children: .combine)
                        .accessibilityIdentifier("keptNotice")
                        .launchTiming("receipt", for: notice.id, when: notice.ok)
                        HStack(spacing: 8) {
                            if notice.resend {
                                let busy = model.busy.contains(notice.id)
                                Button(busy ? String(localized: "Sending…") : String(localized: "Send again")) {
                                    Task { await model.sendKept(notice) }
                                }
                                .buttonStyle(.borderedProminent)
                                .disabled(busy)
                                .accessibilityIdentifier("keptSendAgain")
                            }
                            if notice.recheck {
                                Button("Check status") { Task { await model.recheckRecovery(notice) } }
                                    .buttonStyle(.bordered)
                                    .disabled(model.busy.contains(notice.id))
                            } else {
                                Button(notice.resend ? String(localized: "Discard") : String(localized: "Dismiss")) {
                                    model.dismissKept(notice)
                                }
                                .buttonStyle(.bordered)
                                .disabled(model.busy.contains(notice.id))
                                .accessibilityIdentifier("keptDismiss")
                            }
                        }
                        .font(TendType.meta)
                    }
                }
            }
        }
    }
}
