// What a reported result changed, read on the host that holds the review
// (C1-B, `review_evidence_diff_v1`): the files and lines between the task's
// start and the recorded revision. The host resolves the checkout and both
// revisions itself; this app names the review and renders what comes back,
// paths and patch as plain text.
import SwiftUI

let tendReviewEvidenceCapability = "review_evidence_diff_v1"

struct TendReviewEvidence: Decodable, Equatable, Sendable {
    struct Summary: Decodable, Equatable, Sendable {
        var files = 0
        var added = 0
        var deleted = 0
        var binary = 0

        init(files: Int = 0, added: Int = 0, deleted: Int = 0, binary: Int = 0) {
            self.files = files
            self.added = added
            self.deleted = deleted
            self.binary = binary
        }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            files = (try? values.decodeIfPresent(Int.self, forKey: .files)) ?? 0
            added = (try? values.decodeIfPresent(Int.self, forKey: .added)) ?? 0
            deleted = (try? values.decodeIfPresent(Int.self, forKey: .deleted)) ?? 0
            binary = (try? values.decodeIfPresent(Int.self, forKey: .binary)) ?? 0
        }

        private enum CodingKeys: String, CodingKey { case files, added, deleted, binary }
    }

    struct File: Decodable, Equatable, Sendable {
        var path: String
        var oldPath: String?
        var status: String
        var added: Int?
        var deleted: Int?

        private enum CodingKeys: String, CodingKey {
            case path, status, added, deleted
            case oldPath = "old_path"
        }

        /// "old → new" for a rename, else the path.
        var name: String { oldPath.map { "\($0) → \(path)" } ?? path }
    }

    var reviewID: String
    var host: String
    /// `available`, or `unavailable` with `reason` and `message`.
    var status: String
    var patchDigest: String?
    var baseRevision: String?
    var revision: String?
    var checkoutName: String?
    var summary = Summary()
    var files: [File] = []
    var filesOmitted = 0
    var privatePathsOmitted = 0
    var diff = ""
    var truncated = false
    var reason: String?
    var message: String?

    var isAvailable: Bool { status == "available" }

    private enum CodingKeys: String, CodingKey {
        case host, status, revision, summary, files, diff, truncated, reason, message
        case reviewID = "review_id"
        case patchDigest = "patch_digest"
        case baseRevision = "base_revision"
        case checkoutName = "checkout_name"
        case filesOmitted = "files_omitted"
        case privatePathsOmitted = "private_paths_omitted"
    }

    init(
        reviewID: String, host: String, status: String, baseRevision: String? = nil, revision: String? = nil,
        summary: Summary = Summary(), files: [File] = [], filesOmitted: Int = 0, privatePathsOmitted: Int = 0,
        diff: String = "", truncated: Bool = false, reason: String? = nil, message: String? = nil
    ) {
        self.reviewID = reviewID
        self.host = host
        self.status = status
        self.baseRevision = baseRevision
        self.revision = revision
        self.summary = summary
        self.files = files
        self.filesOmitted = filesOmitted
        self.privatePathsOmitted = privatePathsOmitted
        self.diff = diff
        self.truncated = truncated
        self.reason = reason
        self.message = message
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        reviewID = try values.decode(String.self, forKey: .reviewID)
        host = (try? values.decodeIfPresent(String.self, forKey: .host)) ?? ""
        status = try values.decode(String.self, forKey: .status)
        patchDigest = try? values.decodeIfPresent(String.self, forKey: .patchDigest)
        baseRevision = try? values.decodeIfPresent(String.self, forKey: .baseRevision)
        revision = try? values.decodeIfPresent(String.self, forKey: .revision)
        checkoutName = try? values.decodeIfPresent(String.self, forKey: .checkoutName)
        summary = (try? values.decodeIfPresent(Summary.self, forKey: .summary)) ?? Summary()
        // One row this app cannot read never hides the rest.
        files = ((try? values.decodeIfPresent([TendLenient<File>].self, forKey: .files)) ?? []).compactMap(\.value)
        filesOmitted = (try? values.decodeIfPresent(Int.self, forKey: .filesOmitted)) ?? 0
        privatePathsOmitted = (try? values.decodeIfPresent(Int.self, forKey: .privatePathsOmitted)) ?? 0
        diff = (try? values.decodeIfPresent(String.self, forKey: .diff)) ?? ""
        truncated = (try? values.decodeIfPresent(Bool.self, forKey: .truncated)) ?? false
        reason = try? values.decodeIfPresent(String.self, forKey: .reason)
        message = try? values.decodeIfPresent(String.self, forKey: .message)
    }

    /// Why it cannot be shown, in the source host's words.
    var unavailableText: String {
        if let message = message?.trimmingCharacters(in: .whitespacesAndNewlines), !message.isEmpty { return message }
        return reason ?? String(localized: "The changes are not available")
    }

    /// Nothing ties the result to a patch, which is no fault: a report or
    /// an answer has none. It does not prove there was no code.
    var hasNoPatch: Bool {
        ["no_checkout_record", "no_start_snapshot", "no_revision", "no_base_commit"].contains(reason)
    }
}

// MARK: - Store

/// One review's changes on screen: each block observes only its own.
@MainActor
final class ReviewEvidenceEntry: ObservableObject {
    enum Phase: Equatable {
        case loading
        case loaded(TendReviewEvidence)
        /// The daemon has no `review_evidence_diff` (an older tendd).
        case unsupported
        case failed(String)
    }

    @Published fileprivate(set) var phase: Phase?
    /// The read in flight: a reply to an older one never lands.
    fileprivate var token: UUID?

    /// Reasons a second read can fix: the person is offered Try Again.
    var retryable: Bool {
        switch phase {
        case .failed?: true
        case .loaded(let evidence)?: ["busy", "timed_out", "host_unreachable"].contains(evidence.reason ?? "")
        default: false
        }
    }
}

/// Each review's changes, read once and kept while the app runs: Home and a
/// task page redraw often, and the source host reads git for every ask.
/// Another host's are read and kept only while it is in control mode.
@MainActor
final class ReviewEvidenceStore {
    static let shared = ReviewEvidenceStore()

    private var entries: [String: ReviewEvidenceEntry] = [:]

    static func key(reviewID: String, host: String) -> String { "\(host)\n\(reviewID)" }

    /// This Mac's own reviews, and another host's while this Mac controls it.
    static func readable(_ host: TendFleetHostIdentity) -> Bool {
        host.local || host.mode == "control"
    }

    func entry(reviewID: String, host: String) -> ReviewEvidenceEntry {
        let key = Self.key(reviewID: reviewID, host: host)
        if let entry = entries[key] { return entry }
        let entry = ReviewEvidenceEntry()
        entries[key] = entry
        hostOf[key] = host
        return entry
    }

    private var hostOf: [String: String] = [:]

    /// The Fleet as it stands: every entry of a remote host not in control
    /// mode now (or gone) is cleared and its read in flight fenced, whether
    /// or not anything shows it, so a later look reads again.
    func hostsChanged(_ hosts: [(alias: String, local: Bool, mode: String)]) {
        let readable = Set(hosts.filter { $0.local || $0.mode == "control" }.map(\.alias))
        let local = Set(hosts.filter(\.local).map(\.alias))
        for (key, alias) in hostOf where !readable.contains(alias) && !local.contains(alias) {
            // This Mac's own reviews carry its alias; an empty Fleet (a
            // reconnect) is not a downgrade of it.
            if hosts.isEmpty { continue }
            guard let entry = entries[key], entry.phase != nil || entry.token != nil else { continue }
            entry.token = nil
            entry.phase = nil
        }
    }

    /// Reads it unless it is read or being read; `again` reads once more
    /// after a failure or a transient reason. A host no longer readable
    /// loses what was read from it.
    func load(reviewID: String, host: TendFleetHostIdentity, client: TendIPCClient, again: Bool = false) {
        let entry = entry(reviewID: reviewID, host: host.alias)
        guard Self.readable(host) else {
            entry.token = nil
            entry.phase = nil
            return
        }
        switch entry.phase {
        case .loading?, .unsupported?: return
        case .loaded?, .failed?: if !again { return }
        case nil: break
        }
        let token = UUID()
        entry.token = token
        entry.phase = .loading
        let remote: String? = host.local ? nil : host.alias
        Task {
            let next: ReviewEvidenceEntry.Phase
            do {
                let evidence = try await client.reviewEvidenceDiff(reviewID: reviewID, host: remote)
                next = evidence.map(ReviewEvidenceEntry.Phase.loaded) ?? .unsupported
            } catch {
                next = .failed(error.localizedDescription)
            }
            // Replaced or dropped while it was read.
            guard entry.token == token else { return }
            entry.token = nil
            entry.phase = next
        }
    }
}

// MARK: - View

/// A reported result's changes under its card: a summary line, where and at
/// which revision they were read, then on Review changes the files and the
/// patch.
struct ResultChangesView: View {
    let reviewID: String
    let host: TendFleetHostIdentity
    let model: AppModel
    let autoLoad: Bool
    /// The result asks for a choice: having nothing to review is no news.
    let hasOptions: Bool
    @ObservedObject private var entry: ReviewEvidenceEntry
    @State private var open = false

    init(reviewID: String, host: TendFleetHostIdentity, model: AppModel, autoLoad: Bool, hasOptions: Bool = false) {
        self.reviewID = reviewID
        self.host = host
        self.model = model
        self.autoLoad = autoLoad
        self.hasOptions = hasOptions
        _entry = ObservedObject(wrappedValue: ReviewEvidenceStore.shared.entry(reviewID: reviewID, host: host.alias))
    }

    /// Nothing to review under a choice, unless the person asked to see it.
    static func saysNothing(_ evidence: TendReviewEvidence, hasOptions: Bool, asked: Bool) -> Bool {
        guard hasOptions, !asked else { return false }
        return evidence.hasNoPatch || (evidence.isAvailable && evidence.summary.files == 0 && evidence.privatePathsOmitted == 0)
    }

    private var isHidden: Bool {
        guard ReviewEvidenceStore.readable(host), case .loaded(let evidence)? = entry.phase else { return false }
        return Self.saysNothing(evidence, hasOptions: hasOptions, asked: open)
    }

    var body: some View {
        if !isHidden { changes }
    }

    private var changes: some View {
        VStack(alignment: .leading, spacing: 6) {
            if !ReviewEvidenceStore.readable(host) {
                line(String(localized: "\(host.alias) is registered in observe mode; its changes are read only under control."))
            } else {
                switch entry.phase {
                case nil where !autoLoad:
                    Button("Review changes") {
                        open = true
                        ReviewEvidenceStore.shared.load(reviewID: reviewID, host: host, client: model.client)
                    }
                    .buttonStyle(.tendSecondary)
                    .controlSize(.small)
                case nil, .loading?:
                    line(String(localized: "Reading the changes…"))
                case .unsupported?:
                    line(String(localized: "Update Tend on this Mac to see a result's changes"))
                case .failed(let message)?:
                    retryRow(String(localized: "Couldn't read the changes: \(message)"))
                case .loaded(let evidence)?:
                    if evidence.isAvailable {
                        available(evidence)
                    } else if evidence.hasNoPatch {
                        line(String(localized: "No verified patch is available."))
                    } else if entry.retryable {
                        retryRow(evidence.unavailableText)
                    } else {
                        line(evidence.unavailableText)
                    }
                }
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        // The host's mode is part of the key: a change to it reads again or
        // drops what was read.
        .task(id: "\(ReviewEvidenceStore.key(reviewID: reviewID, host: host.alias))|\(host.mode)") {
            if autoLoad { ReviewEvidenceStore.shared.load(reviewID: reviewID, host: host, client: model.client) }
        }
    }

    private func retryRow(_ text: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            line(text)
                .frame(maxWidth: .infinity, alignment: .leading)
            Button("Try Again") {
                ReviewEvidenceStore.shared.load(reviewID: reviewID, host: host, client: model.client, again: true)
            }
            .buttonStyle(.tendSecondary)
            .controlSize(.small)
        }
    }

    private func line(_ text: String) -> some View {
        Text(verbatim: text)
            .font(TendType.meta)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
            .textSelection(.enabled)
    }

    @ViewBuilder
    private func available(_ evidence: TendReviewEvidence) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: "plusminus")
                .foregroundStyle(.secondary)
            Text("\(evidence.summary.files) files")
                .font(TendType.detail.weight(.medium))
            ChangeCountsLabel(added: evidence.summary.added, deleted: evidence.summary.deleted)
            if evidence.summary.binary > 0 {
                Text("\(evidence.summary.binary) binary")
                    .font(TendType.meta)
                    .foregroundStyle(.secondary)
            }
            Spacer(minLength: 4)
            Button(open ? String(localized: "Hide changes") : String(localized: "Review changes")) { open.toggle() }
                .buttonStyle(.tendSecondary)
                .controlSize(.small)
        }
        if let name = evidence.checkoutName { line(String(localized: "Checkout · \(name)")) }
        let place = evidence.host.isEmpty ? host.alias : evidence.host
        if let digest = evidence.patchDigest {
            line(String(localized: "Filed patch \(String(digest.prefix(12))) on \(place)"))
        } else {
            line(String(localized: "No bound patch") + " · " + String(localized: "On \(place) at \(String((evidence.revision ?? "").prefix(12)))"))
        }
        if evidence.privatePathsOmitted > 0 {
            line(String(localized: "\(evidence.privatePathsOmitted) paths changed before the task started are left out"))
        }
        if open {
            VStack(alignment: .leading, spacing: 2) {
                ForEach(Array(evidence.files.enumerated()), id: \.offset) { _, file in
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        Text(verbatim: file.status)
                            .foregroundStyle(.secondary)
                            .frame(width: 14, alignment: .leading)
                        Text(verbatim: file.name)
                            .lineLimit(2)
                            .truncationMode(.middle)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        ChangeCountsLabel(added: file.added, deleted: file.deleted)
                    }
                    .font(TendType.monoSmall)
                }
            }
            .textSelection(.enabled)
            if evidence.filesOmitted > 0 {
                line(String(localized: "\(evidence.filesOmitted) more files not listed"))
            }
            ScrollView([.horizontal, .vertical]) {
                Text(verbatim: evidence.diff)
                    .font(TendType.monoSmall)
                    .textSelection(.enabled)
                    .fixedSize()
                    .padding(8)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxHeight: 360)
            .background(.background.opacity(0.6), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            if evidence.truncated {
                line(String(localized: "The diff is cut here; the totals above count every file."))
            }
        }
    }
}
