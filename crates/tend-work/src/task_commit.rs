//! "Commit them as <task title>" in Create PR (C5-D): the task's uncommitted
//! changes, committed on the task's branch without the person going to a
//! shell.
//!
//! The preview binds an immutable tree. A complete filed patch can include
//! attributed hunks on files already dirty at task start. For incomplete
//! patches the original path-level plan leaves those files out. Neither
//! plan touches the working tree or commits unrelated staged changes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use tend::work::WorkCheckout;

use crate::task_checkout as git;

/// One uncommitted path and what happened to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitFile {
    pub path: String,
    /// `added`, `modified` or `deleted` against the branch's last commit.
    pub change: &'static str,
}

/// An uncommitted path the commit leaves alone, with why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeftOut {
    pub path: String,
    pub reason: &'static str,
}

/// What "Commit them" would commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitPlan {
    /// The commit message: the task's title.
    pub message: String,
    pub files: Vec<CommitFile>,
    pub left_out: Vec<LeftOut>,
    /// The tree the commit records (and the token binds).
    #[serde(skip)]
    pub(crate) tree: String,
    /// The branch's commit it goes on top of.
    #[serde(skip)]
    pub(crate) parent: String,
}

pub(crate) const BEFORE_START: &str = "It already had changes when the task started.";
pub(crate) const NOT_FROM_TASK: &str = "The task did not change it.";
pub(crate) const PARTLY_STAGED: &str =
    "Its staged version differs from the file; stage or unstage it in Git first.";

/// Tracked paths whose staged version differs both from `HEAD` and from the
/// file on disk: committing the file would drop what was staged.
fn partly_staged(root: &Path) -> Result<BTreeSet<String>> {
    let names = |args: &[&str]| -> Result<BTreeSet<String>> {
        Ok(git::git(root, args)?
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect())
    };
    let staged = names(&[
        "diff",
        "--cached",
        "--name-only",
        "--no-renames",
        "-z",
        "HEAD",
        "--",
    ])?;
    let unstaged = names(&["diff", "--name-only", "--no-renames", "-z", "--"])?;
    Ok(staged.intersection(&unstaged).cloned().collect())
}

/// `(mode, oid)` of `path` in a tree, or in the real index (`tree` None).
fn entry(root: &Path, tree: Option<&str>, path: &str) -> Result<Option<(String, String)>> {
    let out = match tree {
        Some(tree) => git::git(
            root,
            [
                "--literal-pathspecs",
                "ls-tree",
                "-z",
                "--full-tree",
                tree,
                "--",
                path,
            ],
        )?,
        None => git::git(
            root,
            [
                "ls-files",
                "-s",
                "-z",
                "--full-name",
                "--",
                &format!(":(top,literal){path}"),
            ],
        )?,
    };
    let out = out.trim_end_matches('\0');
    let Some((meta, listed)) = out.split_once('\t') else {
        return Ok(None);
    };
    if listed != path {
        bail!("could not read {path} from Git");
    }
    let fields: Vec<&str> = meta.split(' ').collect();
    // ls-tree: mode type oid; ls-files -s: mode oid stage.
    let (mode, oid) = match (tree, fields.as_slice()) {
        (Some(_), [mode, _, oid]) | (None, [mode, oid, "0"]) => (*mode, *oid),
        _ => bail!("{path} is not a plain entry in Git's index"),
    };
    Ok(Some((mode.to_owned(), oid.to_owned())))
}

fn full_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `git diff-tree -r -z` between two trees: `(status, path)` per change.
fn changes(root: &Path, from: &str, to: &str) -> Result<Vec<(char, String)>> {
    let out = git::git(
        root,
        [
            "diff-tree",
            "-r",
            "-z",
            "--no-commit-id",
            "--no-ext-diff",
            "--no-textconv",
            "--name-status",
            "--no-renames",
            "--no-relative",
            "--ignore-submodules=dirty",
            from,
            to,
            "--",
        ],
    )?;
    let mut fields = out.split('\0').filter(|field| !field.is_empty());
    let mut found = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        if path.contains('\u{fffd}') {
            bail!("a changed path is not valid UTF-8");
        }
        found.push((status.chars().next().unwrap_or('M'), path.to_owned()));
    }
    Ok(found)
}

/// A scratch index under the repository's git directory, removed on drop.
struct ScratchIndex(PathBuf);

impl ScratchIndex {
    fn new(root: &Path) -> Result<Self> {
        let path = git::git(
            root,
            [
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                &format!("tend-commit-index-{}", uuid::Uuid::new_v4().simple()),
            ],
        )?;
        Ok(Self(PathBuf::from(path.trim())))
    }

    fn git(&self, root: &Path, args: &[&str]) -> Result<String> {
        git::git_env(root, args, &[("GIT_INDEX_FILE", self.0.as_os_str())])
    }
}

impl Drop for ScratchIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The tree of `parent` with `paths` set to their content in `now` (or
/// removed when `now` has none).
fn tree_with(root: &Path, parent: &str, now: &str, paths: &[String]) -> Result<String> {
    let index = ScratchIndex::new(root)?;
    index.git(root, &["read-tree", parent])?;
    for path in paths {
        let entry = git::git(
            root,
            ["ls-tree", "-z", "--full-tree", now, "--", path.as_str()],
        )?;
        let entry = entry.trim_end_matches('\0');
        let set = entry
            .split_once('\t')
            .filter(|(_, listed)| *listed == path)
            .and_then(|(meta, _)| {
                let mut meta = meta.split(' ');
                Some((meta.next()?.to_owned(), meta.nth(1)?.to_owned()))
            });
        match set {
            Some((mode, oid)) => {
                index.git(
                    root,
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("{mode},{oid},{path}"),
                    ],
                )?;
            }
            None if entry.is_empty() => {
                index.git(root, &["update-index", "--force-remove", "--", path])?;
            }
            None => bail!("could not read {path} from the task's tree"),
        }
    }
    Ok(index.git(root, &["write-tree"])?.trim().to_owned())
}

/// What "Commit them" would commit in `checkout` now, on top of `head`:
/// `None` when nothing uncommitted is the task's, or the task has no start
/// snapshot to tell its changes apart (then the person commits by hand).
///
/// # Errors
/// Git fails.
pub fn plan(checkout: &WorkCheckout, head: &str, message: &str) -> Result<Option<CommitPlan>> {
    let (Some(start), Some(based)) = (
        checkout
            .start_snapshot
            .as_deref()
            .filter(|oid| full_oid(oid)),
        checkout.base_commit.as_deref().filter(|oid| full_oid(oid)),
    ) else {
        return Ok(None);
    };
    let path = Path::new(&checkout.path);
    let root = git::toplevel(path).context("the task's folder is not a Git checkout")?;
    // The whole tree now, staged as at start (the real index copied, then
    // every file from disk), in a scratch index.
    let now_commit = git::snapshot(&root, Some(head))?;
    let now = format!("{now_commit}^{{tree}}");
    let uncommitted = changes(&root, head, &now)?;
    if uncommitted.is_empty() {
        return Ok(None);
    }
    let from_task: BTreeSet<String> = changes(&root, start, &now)?
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    let before_start: BTreeSet<String> = if start.eq_ignore_ascii_case(based) {
        BTreeSet::new()
    } else {
        changes(&root, based, start)?
            .into_iter()
            .map(|(_, path)| path)
            .collect()
    };
    let partly = partly_staged(&root)?;
    let mut files = Vec::new();
    let mut left_out = Vec::new();
    for (status, path) in uncommitted {
        if partly.contains(&path) && !before_start.contains(&path) {
            left_out.push(LeftOut {
                path,
                reason: PARTLY_STAGED,
            });
        } else if before_start.contains(&path) {
            left_out.push(LeftOut {
                path,
                reason: BEFORE_START,
            });
        } else if !from_task.contains(&path) {
            left_out.push(LeftOut {
                path,
                reason: NOT_FROM_TASK,
            });
        } else {
            let change = match status {
                'A' => "added",
                'D' => "deleted",
                _ => "modified",
            };
            files.push(CommitFile { path, change });
        }
    }
    if files.is_empty() {
        return Ok(Some(CommitPlan {
            message: message.to_owned(),
            files,
            left_out,
            tree: String::new(),
            parent: head.to_owned(),
        }));
    }
    let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    let tree = tree_with(&root, head, &now, &paths)?;
    Ok(Some(CommitPlan {
        message: message.to_owned(),
        files,
        left_out,
        tree,
        parent: head.to_owned(),
    }))
}

/// Plan a commit from the same private-hunk projection used for filing.
pub(crate) async fn attributed_plan(
    checkout: &WorkCheckout,
    head: &str,
    message: &str,
) -> Result<Option<CommitPlan>> {
    let (Some(start), Some(base)) = (&checkout.start_snapshot, &checkout.base_commit) else {
        return Ok(None);
    };
    if start == base {
        return Ok(None);
    }
    let root = git::toplevel(Path::new(&checkout.path))
        .context("the task's folder is not a Git checkout")?;
    let snapshot = git::snapshot(&root, Some(head))?;
    let tree = tend::review_evidence::filed::project_commit(checkout, &snapshot)
        .await
        .map_err(anyhow::Error::msg)?;
    let mut files = Vec::new();
    for (status, path) in changes(&root, head, &tree)? {
        let staged = entry(&root, None, &path)?;
        if staged != entry(&root, Some(head), &path)? && staged != entry(&root, Some(&tree), &path)?
        {
            return Ok(None);
        }
        let change = match status {
            'A' => "added",
            'D' => "deleted",
            _ => "modified",
        };
        files.push(CommitFile { path, change });
    }
    let left_out = changes(&root, &tree, &snapshot)?
        .into_iter()
        .filter(|(_, path)| !files.iter().any(|file| &file.path == path))
        .map(|(_, path)| LeftOut {
            path,
            reason: BEFORE_START,
        })
        .collect();
    Ok(Some(CommitPlan {
        message: message.to_owned(),
        files,
        left_out,
        tree,
        parent: head.to_owned(),
    }))
}

/// Git's lock on the real index, held the way Git holds it: `index.lock`
/// created exclusively. While it stands, no `git add`, `git commit` or
/// `git checkout` can change the index or switch the checkout. Released
/// (removed) on drop unless [`IndexLock::replace`] renamed it into place.
struct IndexLock {
    index: PathBuf,
    lock: PathBuf,
    replaced: bool,
}

impl IndexLock {
    fn take(root: &Path) -> Result<Self> {
        let index = PathBuf::from(
            git::git(
                root,
                ["rev-parse", "--path-format=absolute", "--git-path", "index"],
            )?
            .trim(),
        );
        let mut lock = index.clone().into_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
            .map_err(|_| {
                anyhow::anyhow!(
                    "Git is busy in the task's checkout (its index is locked); try again in a moment."
                )
            })?;
        Ok(Self {
            index,
            lock,
            replaced: false,
        })
    }

    /// Make `built` the real index: written into the lock, then renamed
    /// over the index, as Git does.
    fn replace(mut self, built: &Path) -> std::io::Result<()> {
        git::copy_index(built, &self.lock)?;
        std::fs::rename(&self.lock, &self.index)?;
        self.replaced = true;
        Ok(())
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        if !self.replaced {
            let _ = std::fs::remove_file(&self.lock);
        }
    }
}

/// A commit "Commit them" made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Committed {
    pub commit: String,
    /// The commit is on the branch, but Git's index was left as it was:
    /// why, and what the person sees.
    pub index_warning: Option<String>,
}

/// Record `plan` as a commit on `branch` in `checkout`, only while the
/// checkout is still on `branch` at the plan's parent and the person staged
/// nothing new for the committed paths. The real index then takes the
/// committed paths from the new commit; the working tree is not touched.
///
/// All of it runs under Git's own index lock: the checks, the commit and
/// the index refresh are one step no `git add` or `git checkout` can come
/// between.
///
/// # Errors
/// Git is busy in the checkout, the checkout moved or was staged since the
/// preview, Git has no author identity, or Git fails before the branch
/// moved.
pub fn commit(
    checkout: &WorkCheckout,
    branch: &str,
    plan: &CommitPlan,
    deadline: Instant,
) -> Result<Committed> {
    // Whoever runs this may kill it at its own limit; the lock must be gone
    // well before then, so the locked step needs real time left to start.
    if deadline.saturating_duration_since(Instant::now()) < MIN_LOCKED {
        bail!("Not enough time left to commit safely; try again.");
    }
    commit_with(checkout, branch, plan, deadline, |_, _| {})
}

/// The least time the locked step starts with.
const MIN_LOCKED: Duration = Duration::from_secs(10);

/// Where [`commit_with`]'s test hook runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The index lock was just taken.
    Locked,
    /// The commit is on the branch; the index refresh is next.
    BeforeRefresh,
}

fn commit_with(
    checkout: &WorkCheckout,
    branch: &str,
    plan: &CommitPlan,
    deadline: Instant,
    mut hook: impl FnMut(Stage, &Path),
) -> Result<Committed> {
    if plan.files.is_empty() || plan.tree.is_empty() {
        bail!("Nothing of the task's is left to commit.");
    }
    let root = git::toplevel(Path::new(&checkout.path))
        .context("the task's folder is not a Git checkout")?;
    // Every Git command from here on runs under `deadline` (killed at it,
    // refused after it), so the lock is released on this side of any outer
    // limit rather than orphaned by a kill.
    let socket =
        std::env::var_os("TEND_SOCKET").map_or_else(tend::paths::default_socket, PathBuf::from);
    let scope = crate::subprocess::Scope {
        socket,
        deadline,
        cancel: None,
    };
    crate::subprocess::with_scope(scope, || locked(&root, branch, plan, &mut hook))
}

#[allow(clippy::too_many_lines)] // one locked step: check, commit, refresh
fn locked(
    root: &Path,
    branch: &str,
    plan: &CommitPlan,
    hook: &mut impl FnMut(Stage, &Path),
) -> Result<Committed> {
    let root = root.to_path_buf();
    let lock = IndexLock::take(&root)?;
    hook(Stage::Locked, &root);
    let changed = || anyhow::anyhow!("The task's checkout changed since you looked; check again.");
    let on = git::git(&root, ["symbolic-ref", "--quiet", "HEAD"]).map_err(|_| changed())?;
    let head =
        git::git(&root, ["rev-parse", "--verify", "HEAD^{commit}"]).map_err(|_| changed())?;
    if on.trim() != format!("refs/heads/{branch}") || head.trim() != plan.parent {
        return Err(changed());
    }
    // What the person has staged for these paths must still be the
    // branch's version or exactly what is committed: anything else was
    // staged on purpose, and the refresh would drop it.
    let mut committed = Vec::with_capacity(plan.files.len());
    for file in &plan.files {
        let staged = entry(&root, None, &file.path)?;
        let after = entry(&root, Some(&plan.tree), &file.path)?;
        if staged != entry(&root, Some(&plan.parent), &file.path)? && staged != after {
            bail!("{} was staged since you looked; check again.", file.path);
        }
        committed.push((file.path.as_str(), after));
    }
    let made = git::git(
        &root,
        [
            "commit-tree",
            plan.tree.as_str(),
            "-p",
            plan.parent.as_str(),
            "-m",
            plan.message.as_str(),
        ],
    )
    .map_err(|error| {
        let text = format!("{error:#}");
        if text.contains("user.email") || text.contains("user.name") || text.contains("identity") {
            anyhow::anyhow!(
                "Git does not know who you are. Set `git config user.name` and `git config user.email`, then try again."
            )
        } else {
            error
        }
    })?;
    let made = made.trim().to_owned();
    // Only from the previewed commit: a commit made since by anyone else
    // makes this refuse rather than drop it.
    git::git(
        &root,
        [
            "update-ref",
            "-m",
            "tend: commit the task's changes",
            &format!("refs/heads/{branch}"),
            made.as_str(),
            plan.parent.as_str(),
        ],
    )
    .map_err(|_| anyhow::anyhow!("The task's branch moved since you looked; check again."))?;
    hook(Stage::BeforeRefresh, &root);
    // The committed paths take the new commit's entries in a copy of the
    // index, which then replaces it, still under the lock; whatever else
    // the person staged stays staged. The commit stands either way.
    let refreshed = (|| -> Result<()> {
        let shared = git::git(&root, ["rev-parse", "--shared-index-path"])?;
        if !shared.trim().is_empty() {
            bail!("this checkout uses a split index");
        }
        let built = ScratchIndex::new(&root)?;
        if lock.index.exists() {
            git::copy_index(&lock.index, &built.0).context("copy the index")?;
        } else {
            built.git(&root, &["read-tree", &plan.parent])?;
        }
        for (path, after) in &committed {
            match after {
                Some((file_mode, blob)) => built.git(
                    &root,
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("{file_mode},{blob},{path}"),
                    ],
                )?,
                None => built.git(&root, &["update-index", "--force-remove", "--", path])?,
            };
        }
        lock.replace(&built.0).context("replace the index")?;
        Ok(())
    })();
    Ok(Committed {
        index_warning: refreshed.err().map(|error| {
            format!(
                "Committed {}, but Git's index was left as it was ({error:#}), so `git status` may show the committed files as staged. `git reset -q -- <path>` fixes it.",
                &made[..made.len().min(12)]
            )
        }),
        commit: made,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    /// Out of time once the lock is held: the Git command is cut off, the
    /// lock goes with the error, nothing moved, and Git works again. With
    /// too little time left the lock is never taken.
    #[test]
    fn running_out_of_time_under_the_lock_leaves_no_lock_behind() {
        let (_dir, repo, checkout) = started();
        std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        let head = run(&repo, &["rev-parse", "HEAD"]);
        let planned = plan(&checkout, &head, "t").unwrap().unwrap();
        let lock =
            PathBuf::from(run(&repo, &["rev-parse", "--absolute-git-dir"])).join("index.lock");
        // Room for the Git commands before the lock on a slow machine; what is
        // left of it once locked is slept away.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut was_locked = false;
        let result = commit_with(&checkout, "main", &planned, deadline, |stage, _| {
            if stage == Stage::Locked {
                was_locked = lock.exists();
                let left = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(left + Duration::from_millis(100));
            }
        });
        assert!(was_locked, "the lock was taken");
        assert!(result.is_err());
        assert!(!lock.exists(), "no orphaned index.lock");
        assert_eq!(run(&repo, &["rev-parse", "HEAD"]), head);
        run(&repo, &["add", "a.txt"]);
        // Too little time left to start: refused before locking.
        let close = Instant::now() + Duration::from_secs(1);
        assert!(commit(&checkout, "main", &planned, close).is_err());
        assert!(!lock.exists());
    }

    /// A checkout task on `main` whose person had `mine.txt` edited at start.
    fn started() -> (tempfile::TempDir, PathBuf, WorkCheckout) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("app");
        std::fs::create_dir(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        run(&repo, &["config", "user.name", "t"]);
        run(&repo, &["config", "user.email", "t@t"]);
        // A signing setup on the host would make commit-tree prompt.
        run(&repo, &["config", "commit.gpgsign", "false"]);
        for name in ["a.txt", "mine.txt", "gone.txt", "keep.txt"] {
            std::fs::write(repo.join(name), "one\n").unwrap();
        }
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-qm", "init"]);
        let repo = tend::paths::canonicalize(&repo).unwrap();
        std::fs::write(repo.join("mine.txt"), "the person's\n").unwrap();
        let head = run(&repo, &["rev-parse", "HEAD"]);
        let snapshot = git::snapshot(&repo, Some(&head)).unwrap();
        let checkout = WorkCheckout {
            path: repo.display().to_string(),
            branch: Some("main".into()),
            base: Some("main".into()),
            base_commit: Some(head),
            start_snapshot: Some(snapshot),
            ..WorkCheckout::default()
        };
        (dir, repo, checkout)
    }

    #[test]
    fn commits_only_the_tasks_changes_and_exactly_what_was_shown() {
        let (_dir, repo, checkout) = started();
        // The task: an edit, a new file, a deletion, and more on the
        // person's own file.
        std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        std::fs::write(repo.join("new.txt"), "new\n").unwrap();
        std::fs::remove_file(repo.join("gone.txt")).unwrap();
        std::fs::write(repo.join("mine.txt"), "the person's, then the agent's\n").unwrap();
        // Staged since the start: committed with the rest.
        std::fs::write(repo.join("keep.txt"), "staged\n").unwrap();
        run(&repo, &["add", "keep.txt"]);
        // keep.txt changed after the start, so it counts as the task's; only
        // a path changed before the start is the person's.
        let head = run(&repo, &["rev-parse", "HEAD"]);
        let plan = plan(&checkout, &head, "Fix the greeting").unwrap().unwrap();
        let files: Vec<_> = plan
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.change))
            .collect();
        assert_eq!(
            files,
            [
                ("a.txt", "modified"),
                ("gone.txt", "deleted"),
                ("keep.txt", "modified"),
                ("new.txt", "added"),
            ]
        );
        assert_eq!(
            plan.left_out,
            [LeftOut {
                path: "mine.txt".into(),
                reason: BEFORE_START
            }]
        );
        // A change after the preview is not in the commit: the tree is the
        // one shown.
        std::fs::write(repo.join("a.txt"), "three\n").unwrap();
        let made = commit(&checkout, "main", &plan, soon()).unwrap();
        assert!(made.index_warning.is_none(), "{made:?}");
        let made = made.commit;
        assert_eq!(run(&repo, &["rev-parse", "HEAD"]), made);
        assert_eq!(
            run(&repo, &["log", "-1", "--format=%s"]),
            "Fix the greeting"
        );
        assert_eq!(run(&repo, &["show", "HEAD:a.txt"]), "two");
        assert_eq!(run(&repo, &["show", "HEAD:mine.txt"]), "one");
        assert!(run(&repo, &["ls-tree", "HEAD", "gone.txt"]).is_empty());
        // The working tree is as it was; the person's edit and the later
        // change still read as uncommitted, nothing as staged.
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "three\n"
        );
        assert_eq!(run(&repo, &["diff", "--cached", "--name-only"]), "");
        assert_eq!(run(&repo, &["diff", "--name-only"]), "a.txt\nmine.txt");
        assert_eq!(
            run(&repo, &["ls-files", "--others", "--exclude-standard"]),
            ""
        );
        // The branch moved since: refused, nothing dropped.
        let again = plan_again(&checkout, &repo);
        run(&repo, &["commit", "-qam", "someone else"]);
        let moved = run(&repo, &["rev-parse", "HEAD"]);
        assert!(commit(&checkout, "main", &again, soon()).is_err());
        assert_eq!(run(&repo, &["rev-parse", "HEAD"]), moved);
    }

    fn plan_again(checkout: &WorkCheckout, repo: &Path) -> CommitPlan {
        let head = run(repo, &["rev-parse", "HEAD"]);
        plan(checkout, &head, "again").unwrap().unwrap()
    }

    /// A file staged as one version and edited to another stays out: the
    /// commit would drop the staged version. Staging after the look, or a
    /// checkout that moved, refuses; a failed index refresh after the commit
    /// says so and keeps the commit.
    #[test]
    fn staged_versions_are_never_dropped_and_a_moved_checkout_refuses() {
        let (_dir, repo, checkout) = started();
        std::fs::write(repo.join("a.txt"), "staged\n").unwrap();
        run(&repo, &["add", "a.txt"]);
        std::fs::write(repo.join("a.txt"), "working\n").unwrap();
        std::fs::write(repo.join("keep.txt"), "two\n").unwrap();
        let head = run(&repo, &["rev-parse", "HEAD"]);
        let planned = plan(&checkout, &head, "t").unwrap().unwrap();
        let files: Vec<_> = planned.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(files, ["keep.txt"]);
        assert!(planned.left_out.contains(&LeftOut {
            path: "a.txt".into(),
            reason: PARTLY_STAGED
        }));
        // Staged after the look: refused, the staged version kept.
        std::fs::write(repo.join("keep.txt"), "three\n").unwrap();
        run(&repo, &["add", "keep.txt"]);
        std::fs::write(repo.join("keep.txt"), "two\n").unwrap();
        assert!(commit(&checkout, "main", &planned, soon()).is_err());
        assert_eq!(run(&repo, &["rev-parse", "HEAD"]), head);
        assert_eq!(run(&repo, &["show", ":keep.txt"]), "three");
        run(&repo, &["reset", "-q", "--", "keep.txt"]);
        // The checkout moved to another branch: refused.
        let planned = plan(&checkout, &head, "t").unwrap().unwrap();
        run(&repo, &["checkout", "-q", "-b", "other"]);
        assert!(commit(&checkout, "main", &planned, soon()).is_err());
        assert_eq!(run(&repo, &["rev-parse", "main"]), head);
        run(&repo, &["checkout", "-q", "main"]);
        // Git is busy (its index locked): refused before anything moves.
        let lock =
            PathBuf::from(run(&repo, &["rev-parse", "--absolute-git-dir"])).join("index.lock");
        std::fs::write(&lock, "").unwrap();
        assert!(commit(&checkout, "main", &planned, soon()).is_err());
        std::fs::remove_file(&lock).unwrap();
        assert_eq!(run(&repo, &["rev-parse", "main"]), head);
        // Between the checks and the refresh, a person stages another
        // version and switches branches: Git refuses both while the lock
        // stands, so the refresh never drops what they did.
        let tried = std::cell::RefCell::new(Vec::new());
        let later = Instant::now() + Duration::from_secs(60);
        let made = commit_with(&checkout, "main", &planned, later, |stage, root| {
            if stage != Stage::BeforeRefresh {
                return;
            }
            std::fs::write(root.join("keep.txt"), "staged in between\n").unwrap();
            for args in [
                &["add", "keep.txt"][..],
                &["checkout", "-q", "-b", "elsewhere"][..],
            ] {
                let status = std::process::Command::new("git")
                    .arg("-C")
                    .arg(root)
                    .args(args)
                    .status()
                    .unwrap();
                tried.borrow_mut().push(status.success());
            }
        })
        .unwrap();
        assert_eq!(*tried.borrow(), [false, false], "Git waits for the lock");
        assert!(made.index_warning.is_none(), "{made:?}");
        assert_eq!(run(&repo, &["rev-parse", "main"]), made.commit);
        assert_eq!(run(&repo, &["symbolic-ref", "--short", "HEAD"]), "main");
        // The index has the committed version; the person's later edit is
        // on disk, unstaged.
        assert_eq!(run(&repo, &["show", ":keep.txt"]), "two");
        assert_eq!(
            run(&repo, &["diff", "--name-only"]),
            "a.txt\nkeep.txt\nmine.txt"
        );
    }

    /// Git rereads a file whose cached mtime is not older than the index
    /// file's: only that shows an edit that kept the size and mtime. The
    /// refresh rewrites the index, and must not lose such an edit.
    #[test]
    fn the_index_refresh_keeps_a_racy_same_size_edit_visible() {
        let (_dir, repo, checkout) = started();
        let stamp = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let set_mtime = |path: &Path| {
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .and_then(|file| file.set_modified(stamp))
                .unwrap();
        };
        // The ctime cannot be set, and would give the edit away.
        run(&repo, &["config", "core.trustctime", "false"]);
        let keep = repo.join("keep.txt");
        set_mtime(&keep);
        run(&repo, &["add", "keep.txt"]);
        std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        let head = run(&repo, &["rev-parse", "HEAD"]);
        let planned = plan(&checkout, &head, "t").unwrap().unwrap();
        let files: Vec<_> = planned.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(files, ["a.txt"]);

        let index = PathBuf::from(run(&repo, &["rev-parse", "--absolute-git-dir"])).join("index");
        // diff-files never rewrites the index, unlike `git diff` and `status`.
        let edited = || run(&repo, &["diff-files", "--name-only", "--", "keep.txt"]);
        let made = commit_with(&checkout, "main", &planned, soon(), |stage, _| {
            if stage != Stage::BeforeRefresh {
                return;
            }
            std::fs::write(&keep, "two\n").unwrap();
            set_mtime(&keep);
            assert_eq!(edited(), "", "a newer index hides the edit");
            set_mtime(&index);
            assert_eq!(edited(), "keep.txt", "an index as old shows it");
        })
        .unwrap();
        assert!(made.index_warning.is_none(), "{made:?}");
        assert_eq!(run(&repo, &["show", ":keep.txt"]), "one");
        assert_eq!(edited(), "keep.txt", "the refresh hid the edit");
    }

    #[test]
    fn only_the_persons_edits_left_is_nothing_to_commit() {
        let (_dir, repo, checkout) = started();
        let head = run(&repo, &["rev-parse", "HEAD"]);
        let plan = plan(&checkout, &head, "t").unwrap().unwrap();
        assert!(plan.files.is_empty());
        assert_eq!(plan.left_out.len(), 1);
        assert!(commit(&checkout, "main", &plan, soon()).is_err());
        // Without a start snapshot there is no plan.
        let bare = WorkCheckout {
            start_snapshot: None,
            ..checkout
        };
        assert!(super::plan(&bare, &head, "t").unwrap().is_none());
    }
}
