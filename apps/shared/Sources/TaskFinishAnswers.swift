// What a person does with a task once its result is accepted (C2-C):
// `tend work pr|cleanup --json`, as the Mac's bundled CLI prints it and the
// dashboard's `/api/tasks/…/pr|cleanup` answers it. Shared by Tend for Mac
// and the iOS app.
import Foundation

enum TendTaskFinish {
    struct Receipt: Decodable, Equatable, Sendable {
        let state: String
        let host: String
    }

    struct Failure: Decodable, LocalizedError, Sendable {
        let error: String
        let receipt: Receipt?
        var errorDescription: String? { error }
    }

    static func decode<Value: Decodable>(_ type: Value.Type, from data: Data) throws -> Value {
        let decoder = JSONDecoder()
        if let failure = try? decoder.decode(Failure.self, from: data) { throw failure }
        return try decoder.decode(Value.self, from: data)
    }

    struct PRPreview: Decodable, Equatable, Sendable {
        let enabled: Bool
        let reason: String?
        let branch: String?
        let base: String?
        let remote: String?
        let remoteURL: String?
        /// `[HOST/]OWNER/REPO`: where the pull request opens.
        let repo: String?
        let commits: Int
        let uncommitted: Bool
        let existingURL: String?
        /// "Commit them as <title>": absent from an older tend.
        var commit: CommitOffer? = nil
        let token: String

        enum CodingKeys: String, CodingKey {
            case enabled, reason, branch, base, remote, repo, commits, uncommitted, token, commit
            case remoteURL = "remote_url"
            case existingURL = "existing_url"
        }
    }

    struct CommitFile: Decodable, Equatable, Sendable, Hashable {
        let path: String
        /// `added`, `modified` or `deleted`.
        let change: String
    }

    struct LeftOut: Decodable, Equatable, Sendable, Hashable {
        let path: String
        let reason: String
    }

    /// The task's uncommitted changes Create PR offers to commit first,
    /// exactly as listed; `token` is empty when none of them is the task's.
    struct CommitOffer: Decodable, Equatable, Sendable {
        let message: String
        let files: [CommitFile]
        let leftOut: [LeftOut]
        let token: String

        enum CodingKeys: String, CodingKey {
            case message, files, token
            case leftOut = "left_out"
        }

        var canCommit: Bool { !files.isEmpty && !token.isEmpty }
    }

    struct CommitDone: Decodable, Equatable, Sendable {
        let commit: String
        let branch: String
        let files: Int
        /// Committed, but Git's index was not refreshed: what to do.
        let indexWarning: String?
        var receipt: Receipt?

        enum CodingKeys: String, CodingKey {
            case commit, branch, files, receipt
            case indexWarning = "index_warning"
        }

        /// What happened, in words.
        var outcome: String {
            let done = String(localized: "Committed \(files) files on \(branch).")
            return indexWarning.map { "\(done) \($0)" } ?? done
        }
    }

    struct PRCreated: Decodable, Equatable, Sendable {
        let url: String
        let created: Bool
        let linkWarning: String?
        var receipt: Receipt?

        enum CodingKeys: String, CodingKey {
            case url, created, receipt
            case linkWarning = "link_warning"
        }
    }

    struct Pane: Decodable, Equatable, Sendable {
        let pane: String
        let agent: String
    }

    struct Worktree: Decodable, Equatable, Sendable {
        let path: String
        let branch: String?
        let remove: Bool
        let reason: String?
    }

    struct CleanupPreview: Decodable, Equatable, Sendable {
        /// Why Clean up is not offered now (a reopened task, a newer result).
        let reason: String?
        let close: [Pane]
        let keepPanes: [String]
        let worktree: Worktree?
        let nothing: Bool
        let token: String

        enum CodingKeys: String, CodingKey {
            case reason, close, worktree, nothing, token
            case keepPanes = "keep_panes"
        }
    }

    struct CleanupDone: Decodable, Equatable, Sendable {
        let closed: [String]
        let skipped: [[String]]
        let removedWorktree: String?
        let worktreeKept: String?
        var receipt: Receipt?

        enum CodingKeys: String, CodingKey {
            case closed, skipped, receipt
            case removedWorktree = "removed_worktree"
            case worktreeKept = "worktree_kept"
        }
    }

    /// The preview in words: what Create PR pushes where.
    static func prLine(_ preview: PRPreview) -> String {
        if let reason = preview.reason { return reason }
        if preview.existingURL != nil { return String(localized: "A pull request from this branch is already open.") }
        return String(localized: "Pushes \(preview.branch ?? "?") to \(preview.remote ?? "?") (\(preview.remoteURL ?? "?")) and opens a pull request on \(preview.repo ?? "?") into \(preview.base ?? "?"): \(preview.commits) commits.")
    }

    /// One listed file: what happened to it, and where.
    static func commitLine(_ file: CommitFile) -> String {
        switch file.change {
        case "added": String(localized: "Added \(file.path)")
        case "deleted": String(localized: "Deleted \(file.path)")
        default: String(localized: "Changed \(file.path)")
        }
    }

    /// A file the commit leaves alone, and why.
    static func leftOutLine(_ left: LeftOut) -> String {
        String(localized: "Not committed: \(left.path). \(left.reason)")
    }

    /// The preview in words, one line per thing Clean up does or keeps.
    static func cleanupLines(_ preview: CleanupPreview) -> [String] {
        if let reason = preview.reason { return [reason] }
        var lines = preview.close.map { String(localized: "Closes \($0.pane) (\($0.agent)), which tend started.") }
        lines += preview.keepPanes.map { String(localized: "Keeps \($0): tend did not start it.") }
        if let tree = preview.worktree {
            lines.append(tree.remove
                ? String(localized: "Removes the worktree \(tree.path). Branch \(tree.branch ?? "?") and its commits stay.")
                : String(localized: "Keeps the worktree \(tree.path): \(tree.reason ?? "")"))
        }
        if preview.nothing { lines.append(String(localized: "Nothing to clean up.")) }
        return lines
    }
}

