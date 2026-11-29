// A task's tree now, staged the way tend staged it at start (Task
// contract: `start_snapshot`), so "since the task started" means the same
// thing on both ends: the real index copied, then `add -A`, all in a
// scratch index and a scratch object store. Nothing the person staged moves
// and nothing lands in the repository's objects.
import Foundation

/// One staged tree, alive while something reads from it; its scratch
/// directory goes with it.
final class TaskTreeSession: @unchecked Sendable {
    let root: String
    let snapshot: String
    let scratch: GitScratch
    private let directory: String

    private init(root: String, snapshot: String, scratch: GitScratch, directory: String) {
        self.root = root
        self.snapshot = snapshot
        self.scratch = scratch
        self.directory = directory
    }

    deinit {
        try? FileManager.default.removeItem(atPath: directory)
    }

    /// Stages the tree at `root` against `snapshot`; nil when the snapshot
    /// is not a commit here or git fails.
    static func prepare(root: String, snapshot: String, git: GitRunner) async -> TaskTreeSession? {
        guard TendRevisionSpec.isCommitSHA(snapshot) else { return nil }
        let verify = await git.run(["rev-parse", "--verify", "--quiet", "--end-of-options", snapshot + "^{commit}"], in: root, limit: 4096, timeout: 10)
        guard verify.status == 0 else { return nil }
        let paths = await git.run(
            ["rev-parse", "--path-format=absolute", "--git-path", "objects", "--git-path", "index"],
            in: root, limit: 8192, timeout: 5
        )
        let lines = paths.stdoutText.split(separator: "\n").map(String.init)
        guard paths.status == 0, lines.count == 2, lines.allSatisfy({ $0.hasPrefix("/") }) else { return nil }
        let (objects, realIndex) = (lines[0], lines[1])

        let directory = (NSTemporaryDirectory() as NSString).appendingPathComponent("tend-task-\(UUID().uuidString)")
        let scratchObjects = (directory as NSString).appendingPathComponent("objects")
        guard (try? FileManager.default.createDirectory(atPath: scratchObjects, withIntermediateDirectories: true)) != nil else { return nil }
        let scratch = GitScratch(index: (directory as NSString).appendingPathComponent("index"), objects: scratchObjects, alternate: objects)
        let session = TaskTreeSession(root: root, snapshot: snapshot, scratch: scratch, directory: directory)

        // As at start: the real index first, so a file staged and since
        // ignored stays in the tree and one removed from it goes; without
        // an index yet, HEAD.
        let shared = await git.run(["rev-parse", "--shared-index-path"], in: root, limit: 4096, timeout: 5)
        let split = shared.status == 0 && !shared.stdoutText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        if split {
            // A split index links a shared part in the git directory that a
            // copy would touch: rebuild its entries into the scratch index.
            let entries = await git.run(["ls-files", "-s", "-z"], in: root, limit: ChangesLoader.statusLimit, timeout: 15)
            guard entries.status == 0, !entries.truncated else { return nil }
            let list = (directory as NSString).appendingPathComponent("entries")
            guard FileManager.default.createFile(atPath: list, contents: entries.stdout) else { return nil }
            let fill = await git.run(["update-index", "-z", "--index-info"], in: root, limit: 64 * 1024, timeout: 30, scratch: scratch, input: list)
            guard fill.status == 0 else { return nil }
            // The flags `--index-info` leaves behind: skip-worktree (a sparse
            // checkout's files absent from disk) and assume-unchanged, each
            // set again so `add -A` treats those files as the copy would.
            let tagged = await git.run(["ls-files", "-v", "-z"], in: root, limit: ChangesLoader.statusLimit, timeout: 15)
            guard tagged.status == 0, !tagged.truncated else { return nil }
            var skip: [Data] = []
            var assumed: [Data] = []
            for entry in tagged.stdout.split(separator: 0) where entry.count > 2 {
                let tag = entry[entry.startIndex]
                let path = Data(entry.dropFirst(2))
                if tag == UInt8(ascii: "S") || tag == UInt8(ascii: "s") { skip.append(path) }
                if (UInt8(ascii: "a")...UInt8(ascii: "z")).contains(tag) { assumed.append(path) }
            }
            for (flag, paths) in [("--skip-worktree", skip), ("--assume-unchanged", assumed)] where !paths.isEmpty {
                let file = (directory as NSString).appendingPathComponent("flag\(flag)")
                guard FileManager.default.createFile(atPath: file, contents: Data(paths.joined(separator: [0]))) else { return nil }
                let set = await git.run(["update-index", flag, "-z", "--stdin"], in: root, limit: 64 * 1024, timeout: 30, scratch: scratch, input: file)
                guard set.status == 0 else { return nil }
            }
        } else if FileManager.default.fileExists(atPath: realIndex) {
            guard (try? FileManager.default.copyItem(atPath: realIndex, toPath: scratch.index)) != nil else { return nil }
        } else {
            let head = await git.run(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"], in: root, limit: 4096, timeout: 5)
            if head.status == 0 {
                let read = await git.run(["read-tree", "HEAD"], in: root, limit: 64 * 1024, timeout: 15, scratch: scratch)
                guard read.status == 0 else { return nil }
            }
        }
        let add = await git.run(["add", "-A", "--", "."], in: root, limit: 64 * 1024, timeout: 30, scratch: scratch)
        guard add.status == 0 else { return nil }
        return session
    }

    private static let diffFlags = ["--no-ext-diff", "--no-textconv", "--src-prefix=a/", "--dst-prefix=b/", "-U3"]

    /// The files changed since the snapshot, with their counts; nil when
    /// git fails or the answer was cut.
    func files(git: GitRunner) async -> [ChangedFile]? {
        async let names = git.run(["diff", "--cached", "--name-status", "-z", "-M", "--no-ext-diff", snapshot], in: root, limit: ChangesLoader.statusLimit, timeout: 20, scratch: scratch)
        async let numbers = git.run(["diff", "--cached", "--numstat", "-z", "-M", "--no-ext-diff", "--no-textconv", snapshot], in: root, limit: ChangesLoader.statusLimit, timeout: 20, scratch: scratch)
        let nameOutput = await names
        let numberOutput = await numbers
        guard nameOutput.status == 0, numberOutput.status == 0, !nameOutput.truncated, !numberOutput.truncated else { return nil }
        let counts = GitNumstatParser.parse(numberOutput.stdout)
        return GitNameStatusParser.parse(nameOutput.stdout).map { file in
            var file = file
            if let value = counts[file.path] { file.apply(value) }
            return file
        }
    }

    /// The per-file counts alone, for the task page's summary line.
    func counts(git: GitRunner) async -> [LineCounts]? {
        let numstat = await git.run(
            ["diff", "--cached", "--numstat", "-z", "-M", "--no-ext-diff", "--no-textconv", snapshot],
            in: root, limit: ChangesLoader.statusLimit, timeout: 20, scratch: scratch
        )
        guard numstat.status == 0, !numstat.truncated else { return nil }
        return Array(GitNumstatParser.parse(numstat.stdout).values)
    }

    /// One file's diff since the snapshot.
    func diff(_ file: ChangedFile, git: GitRunner) async -> GitOutput {
        var paths = [file.path]
        if let origPath = file.origPath { paths.insert(origPath, at: 0) }
        return await git.run(
            ["diff", "--cached", "-M"] + Self.diffFlags + [snapshot, "--"] + paths,
            in: root, limit: ChangesLoader.diffLimit, timeout: 10, scratch: scratch
        )
    }

    /// Diffs of several files at once, for the viewed marks' fingerprints.
    func diff(paths: [String], git: GitRunner) async -> GitOutput {
        await git.run(
            ["diff", "--cached", "-M"] + Self.diffFlags + [snapshot, "--"] + paths,
            in: root, limit: ChangesLoader.statusLimit, timeout: 20, scratch: scratch
        )
    }
}
