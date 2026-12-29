//! The Git side of a task start (docs/proposals/APPROACHABLE.md, Task
//! contract): what the picked folder is, a snapshot of its whole tree that
//! touches nothing, the per-checkout start lock, and the task's own
//! worktree.

use std::ffi::OsStr;
use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Serialize;

/// What the picked folder is, read without changing anything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Inspect {
    pub selected: PathBuf,
    /// Git toplevel; absent for a folder outside any Git checkout.
    pub source: Option<PathBuf>,
    /// Checked-out branch; absent when detached or not Git.
    pub branch: Option<String>,
    /// `HEAD`; absent on an unborn branch or outside Git.
    pub head: Option<String>,
    /// Tracked or untracked (not ignored) changes against `HEAD`.
    pub dirty: bool,
}

impl Inspect {
    /// The base a new worktree starts from: the branch, or the commit when
    /// detached.
    #[must_use]
    pub fn base(&self) -> Option<String> {
        self.branch.clone().or_else(|| self.head.clone())
    }

    /// `selected`'s place inside a checkout rooted at `root`.
    #[must_use]
    pub fn within(&self, root: &Path) -> PathBuf {
        let subdir = self.subdir();
        if subdir.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(subdir)
        }
    }

    /// `selected` relative to `source` (empty at the toplevel).
    #[must_use]
    pub fn subdir(&self) -> PathBuf {
        self.source
            .as_deref()
            .and_then(|source| self.selected.strip_prefix(source).ok())
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }
}

pub fn inspect(selected: &Path) -> Result<Inspect> {
    let selected = tend::paths::canonicalize(selected)
        .with_context(|| format!("resolve project folder {}", selected.display()))?;
    if !selected.is_dir() {
        bail!("project folder is not a directory: {}", selected.display());
    }
    let Ok(top) = git(&selected, ["rev-parse", "--show-toplevel"]) else {
        return Ok(Inspect {
            selected,
            ..Inspect::default()
        });
    };
    let source = tend::paths::canonicalize(Path::new(top.trim()))?;
    let head = git(
        &source,
        ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )
    .ok()
    .map(|out| out.trim().to_owned())
    .filter(|sha| !sha.is_empty());
    let branch = git(&source, ["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|out| out.trim().to_owned())
        .filter(|name| !name.is_empty());
    let dirty = !git(
        &source,
        ["status", "--porcelain", "--untracked-files=normal"],
    )?
    .trim()
    .is_empty();
    Ok(Inspect {
        selected,
        source: Some(source),
        // An unborn branch has a name but nothing to start a worktree from.
        branch: if head.is_some() { branch } else { None },
        head,
        dirty,
    })
}

/// Whether `branch` is the repository's default branch: the branch a
/// remote's `HEAD` names (the branch's own remote first, then `origin`),
/// else, with no remote `HEAD` known, `main` or `master`.
#[must_use]
pub fn is_default_branch(source: &Path, branch: &str) -> bool {
    let upstream = git(
        source,
        ["config", "--get", &format!("branch.{branch}.remote")],
    )
    .ok()
    .map(|out| out.trim().to_owned())
    .filter(|remote| !remote.is_empty() && remote != ".");
    let mut remotes: Vec<String> = upstream.into_iter().collect();
    if !remotes.iter().any(|remote| remote == "origin") {
        remotes.push("origin".into());
    }
    for remote in remotes {
        let Ok(head) = git(
            source,
            [
                "symbolic-ref",
                "--quiet",
                "--short",
                &format!("refs/remotes/{remote}/HEAD"),
            ],
        ) else {
            continue;
        };
        if let Some(default) = head.trim().strip_prefix(&format!("{remote}/")) {
            return default == branch;
        }
    }
    matches!(branch, "main" | "master")
}

/// Git's toplevel for `dir`, canonical; `None` outside Git or when `dir`
/// is gone.
#[must_use]
pub fn toplevel(dir: &Path) -> Option<PathBuf> {
    let out = git(dir, ["rev-parse", "--show-toplevel"]).ok()?;
    tend::paths::canonicalize(Path::new(out.trim())).ok()
}

/// Commit the whole tree of `source` (tracked and untracked, not ignored)
/// through a temporary index, with `parent` as its parent. The working tree
/// and the real index are not touched. Returns the commit.
pub fn snapshot(source: &Path, parent: Option<&str>) -> Result<String> {
    let index = PathBuf::from(
        git(
            source,
            [
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                &format!("tend-task-index-{}", uuid::Uuid::new_v4().simple()),
            ],
        )?
        .trim(),
    );
    let result = (|| {
        let with_index =
            |args: &[&str]| git_env(source, args, &[("GIT_INDEX_FILE", index.as_os_str())]);
        // Start from the real index, so a file staged and then ignored is
        // still in the tree; `add -A` then takes every file's content from
        // disk. Without an index yet, start from the parent.
        let real = PathBuf::from(
            git(
                source,
                ["rev-parse", "--path-format=absolute", "--git-path", "index"],
            )?
            .trim(),
        );
        if real.exists() {
            copy_index(&real, &index).context("copy the index")?;
        } else if let Some(parent) = parent {
            with_index(&["read-tree", parent])?;
        }
        with_index(&["add", "-A", "--", ":/"])?;
        let tree = with_index(&["write-tree"])?.trim().to_owned();
        let mut args = vec![
            "commit-tree",
            tree.as_str(),
            "-m",
            "tend: task start snapshot",
        ];
        if let Some(parent) = parent {
            args.extend(["-p", parent]);
        }
        let ident: [(&str, &OsStr); 4] = [
            ("GIT_AUTHOR_NAME", OsStr::new("Tend")),
            ("GIT_AUTHOR_EMAIL", OsStr::new("tend@localhost")),
            ("GIT_COMMITTER_NAME", OsStr::new("Tend")),
            ("GIT_COMMITTER_EMAIL", OsStr::new("tend@localhost")),
        ];
        Ok(git_env(source, &args, &ident)?.trim().to_owned())
    })();
    let _ = std::fs::remove_file(&index);
    result
}

/// Copy a Git index with its permissions and modification time, creating
/// `to` or overwriting it in place.
///
/// The time is part of what the index says. Git trusts an entry's cached
/// stat data only when the file is older than the index; a file as new as
/// the index may have been edited again within the same timestamp, so Git
/// compares its content ("racy Git"). A copy stamped with the current time
/// makes such an entry look settled, and a same-size edit is then missed.
///
/// Time and bytes come from one open file, so an index Git renames into
/// place meanwhile cannot mix the two. The time is read first: if the file
/// is written in place instead, the copy is only dated too early, which
/// costs Git a content check. Failing to set it fails the copy.
pub(crate) fn copy_index(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut source = File::open(from)?;
    let metadata = source.metadata()?;
    let modified = metadata.modified()?;
    let mut copy = File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .open(to)?;
    copy.set_permissions(metadata.permissions())?;
    std::io::copy(&mut source, &mut copy)?;
    // Last, as writing moves the time.
    copy.set_modified(modified)
}

/// The ref that keeps a task's start snapshot from being collected. Each
/// id is one ref component: anything Git does not allow in one, and `%`,
/// is written as `%XX`.
#[must_use]
pub fn snapshot_ref(workspace: &str, work: &str) -> String {
    format!(
        "refs/tend/task/{}/{}/start",
        ref_component(workspace),
        ref_component(work)
    )
}

fn ref_component(raw: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(raw.len());
    for (index, byte) in raw.bytes().enumerate() {
        let plain = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_')
            || (byte == b'.' && index > 0);
        if plain {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    if out.to_ascii_lowercase().ends_with(".lock") || out.contains("..") {
        out = out.replace('.', "%2E");
    }
    out
}

pub fn pin(source: &Path, refname: &str, commit: &str) -> Result<()> {
    git(source, ["update-ref", refname, commit]).map(drop)
}

/// The branch a task's worktree gets.
#[must_use]
pub fn task_branch(work: &str) -> String {
    format!("task/{}", work.to_ascii_lowercase())
}

/// Where a task's worktree goes: beside the repo, as `work up` does.
#[must_use]
pub fn worktree_root(source: &Path, work: &str) -> PathBuf {
    let name = source
        .file_name()
        .map_or_else(|| "repo".into(), |name| name.to_string_lossy().into_owned());
    source
        .parent()
        .unwrap_or(source)
        .join(format!("{name}-worktrees"))
        .join(work.to_ascii_lowercase())
}

/// Held from the busy check until the task is saved, so two starts in one
/// checkout cannot both find it free. The lock file lives in the
/// checkout's Git common dir (or the folder itself outside Git).
pub struct StartLock {
    _file: File,
}

pub fn lock(inspect: &Inspect) -> Result<StartLock> {
    let dir = match &inspect.source {
        Some(source) => PathBuf::from(
            git(
                source,
                ["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?
            .trim(),
        ),
        None => inspect.selected.clone(),
    };
    let path = dir.join("tend-task-start.lock");
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    file.lock()
        .with_context(|| format!("lock {}", path.display()))?;
    Ok(StartLock { _file: file })
}

/// What [`ensure_worktree`] found or made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    /// The worktree's toplevel.
    pub root: PathBuf,
    pub branch: String,
    pub created: bool,
}

/// Create the task's worktree at `root` on a new `branch` from exactly
/// `base_commit`, with a receipt begun before Git runs. A retry finds this
/// Work's own receipt and a worktree on `branch` at `base_commit`, and
/// reuses it; anything else at `root`, or an existing `branch`, refuses.
pub fn ensure_worktree(
    source: &Path,
    root: &Path,
    branch: &str,
    base_commit: &str,
    workspace: &str,
    work: &str,
) -> Result<Worktree> {
    let origin = || tend::worktree_receipt::ReceiptOrigin::Work {
        workspace: Some(workspace.to_owned()),
        work: work.to_owned(),
    };
    if root.exists() {
        // Compare resolved paths: a symlinked parent is still this tree.
        let resolved = tend::paths::canonicalize(root)?;
        let root = resolved.as_path();
        let head = git(root, ["rev-parse", "HEAD"]).ok();
        let on_branch = git(root, ["symbolic-ref", "--quiet", "--short", "HEAD"])
            .is_ok_and(|out| out.trim() == branch);
        let at_base = head.as_deref().map(str::trim) == Some(base_commit);
        let same_repo = common_dir(root).is_some() && common_dir(root) == common_dir(source);
        let shape = on_branch && at_base && same_repo && toplevel(root).as_deref() == Some(root);
        let owned = if receipts_enabled() {
            match own_receipt(root, workspace, work) {
                // Made and marked: the mark and the common dir must match.
                Some(receipt) if receipt.state == tend::worktree_receipt::ReceiptState::Created => {
                    receipt.owns_at(root) == Some(true)
                }
                // Git made it, then the receipt was not completed: finish
                // it now (saved) when the tree is exactly what was asked.
                Some(receipt) if shape => {
                    receipt
                        .finish(Some(base_commit.to_owned()))
                        .context("complete the worktree receipt")?;
                    true
                }
                _ => false,
            }
        } else {
            true
        };
        if owned && shape {
            return Ok(Worktree {
                root: root.to_path_buf(),
                branch: branch.to_owned(),
                created: false,
            });
        }
        bail!(
            "{} already exists and is not this task's worktree",
            root.display()
        );
    }
    if git(
        source,
        [
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_ok()
    {
        bail!("branch {branch} already exists in {}", source.display());
    }
    if let Some(parent) = root.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    // The receipt is the proof that tend made this tree; without one there
    // is no start (test builds write none, as `work up`'s do not).
    let receipt = if receipts_enabled() {
        Some(
            tend::worktree_receipt::WorktreeReceipt::begin(
                source,
                root,
                Some(branch.to_owned()),
                Some(base_commit.to_owned()),
                origin(),
            )
            .context("write the worktree receipt")?,
        )
    } else {
        None
    };
    let root_text = root.to_string_lossy();
    if let Err(error) = git(
        source,
        [
            "worktree",
            "add",
            "-b",
            branch,
            root_text.as_ref(),
            base_commit,
        ],
    ) {
        if let Some(receipt) = receipt {
            let _ = receipt.fail();
        }
        return Err(error).with_context(|| format!("create worktree {}", root.display()));
    }
    if let Some(receipt) = receipt {
        receipt
            .finish(Some(base_commit.to_owned()))
            .context("complete the worktree receipt")?;
    }
    Ok(Worktree {
        root: tend::paths::canonicalize(root)?,
        branch: branch.to_owned(),
        created: true,
    })
}

fn common_dir(dir: &Path) -> Option<PathBuf> {
    let out = git(
        dir,
        ["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok()?;
    tend::paths::canonicalize(Path::new(out.trim())).ok()
}

fn receipts_enabled() -> bool {
    !cfg!(any(test, feature = "test-no-receipts"))
}

/// The receipt of the worktree tend created for this Work at `root`, when
/// the tree there still carries its mark.
#[must_use]
pub fn owned_worktree(
    root: &Path,
    workspace: &str,
    work: &str,
) -> Option<tend::worktree_receipt::WorktreeReceipt> {
    own_receipt(root, workspace, work).filter(|receipt| {
        receipt.state == tend::worktree_receipt::ReceiptState::Created
            && receipt.owns_at(root) == Some(true)
    })
}

fn own_receipt(
    root: &Path,
    workspace: &str,
    work: &str,
) -> Option<tend::worktree_receipt::WorktreeReceipt> {
    use tend::worktree_receipt::{ReceiptOrigin, ReceiptState};
    tend::worktree_receipt::list().into_iter().find(|receipt| {
        // The receipt holds the path as given; compare it resolved too.
        (receipt.location() == root
            || tend::paths::canonicalize(receipt.location()).is_ok_and(|path| path == root))
            && matches!(
                receipt.state,
                ReceiptState::Creating | ReceiptState::Created
            )
            && matches!(&receipt.origin, ReceiptOrigin::Work { workspace: Some(ws), work: w }
                if ws == workspace && w == work)
    })
}

pub(crate) fn git<I, S>(dir: &Path, args: I) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<_> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_owned())
        .collect();
    git_env(dir, &args, &[])
}

pub(crate) fn git_env<S: AsRef<OsStr>>(
    dir: &Path,
    args: &[S],
    env: &[(&str, &OsStr)],
) -> Result<String> {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(dir).args(args);
    // Discover from `dir` alone: an inherited selector would name the
    // caller's checkout instead.
    for selector in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
    ] {
        command.env_remove(selector);
    }
    for (key, value) in env {
        command.env(key, value);
    }
    let output = crate::subprocess::output(&mut command).context("run git")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let name = args.first().map_or_else(
            || "command".into(),
            |arg| arg.as_ref().to_string_lossy().into_owned(),
        );
        bail!(
            "git {name} failed{}",
            if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            }
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("app");
        std::fs::create_dir(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "ignored\n").unwrap();
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-qm", "init"]);
        let repo = tend::paths::canonicalize(&repo).unwrap();
        (dir, repo)
    }

    #[test]
    fn the_default_branch_is_the_remote_head_else_main_or_master() {
        let (_dir, repo) = repo();
        assert!(is_default_branch(&repo, "main"));
        assert!(is_default_branch(&repo, "master"));
        assert!(!is_default_branch(&repo, "feature"));
        // A remote's HEAD wins over the name.
        run(&repo, &["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
        run(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        );
        assert!(is_default_branch(&repo, "trunk"));
        assert!(!is_default_branch(&repo, "main"));
    }

    #[test]
    fn a_folder_outside_git_has_no_git_fields() {
        let dir = tempfile::tempdir().unwrap();
        let found = inspect(dir.path()).unwrap();
        assert!(found.source.is_none() && found.head.is_none() && found.base().is_none());
    }

    #[test]
    fn inspect_reads_branch_head_dirt_and_subdir() {
        let (_dir, repo) = repo();
        std::fs::create_dir(repo.join("sub")).unwrap();
        let clean = inspect(&repo.join("sub")).unwrap();
        assert_eq!(clean.source.as_deref(), Some(repo.as_path()));
        assert_eq!(clean.branch.as_deref(), Some("main"));
        assert_eq!(clean.subdir(), PathBuf::from("sub"));
        assert_eq!(clean.within(Path::new("/wt")), PathBuf::from("/wt/sub"));
        let top = inspect(&repo).unwrap();
        assert_eq!(top.within(Path::new("/wt")).to_str(), Some("/wt"));
        assert!(!clean.dirty);
        std::fs::write(repo.join("new.txt"), "x").unwrap();
        assert!(inspect(&repo).unwrap().dirty);
        run(&repo, &["checkout", "-q", "--detach"]);
        let detached = inspect(&repo).unwrap();
        assert!(detached.branch.is_none());
        assert_eq!(detached.base(), detached.head);
    }

    #[test]
    fn snapshot_holds_untracked_files_and_touches_nothing() {
        let (_dir, repo) = repo();
        std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        std::fs::write(repo.join("untracked.txt"), "u\n").unwrap();
        std::fs::write(repo.join("ignored"), "i\n").unwrap();
        let before = git(&repo, ["status", "--porcelain"]).unwrap();
        let head = inspect(&repo).unwrap().head.unwrap();
        let snap = snapshot(&repo, Some(&head)).unwrap();
        assert_eq!(git(&repo, ["status", "--porcelain"]).unwrap(), before);
        let files = git(&repo, ["ls-tree", "--name-only", &snap]).unwrap();
        assert!(files.contains("untracked.txt") && !files.contains("ignored"));
        assert_eq!(
            git(&repo, ["show", &format!("{snap}:a.txt")]).unwrap(),
            "two\n"
        );
        assert_eq!(
            git(&repo, ["rev-parse", &format!("{snap}^")])
                .unwrap()
                .trim(),
            head
        );
        pin(&repo, &snapshot_ref("app", "TASK-X"), &snap).unwrap();
        // Changes from the snapshot count only what came after it.
        std::fs::write(repo.join("later.txt"), "l\n").unwrap();
        let later = snapshot(&repo, Some(&head)).unwrap();
        let diff = git(&repo, ["diff", "--name-only", &snap, &later]).unwrap();
        assert_eq!(diff.trim(), "later.txt");
    }

    #[test]
    fn snapshot_sees_a_same_size_edit_made_in_the_index_timestamp() {
        let (_dir, repo) = repo();
        let head = inspect(&repo).unwrap().head.unwrap();
        run(&repo, &["config", "core.trustctime", "false"]);
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let set_mtime = |path: &Path| {
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
        };
        let file = repo.join("a.txt");
        std::fs::write(&file, "one\n").unwrap();
        set_mtime(&file);
        run(&repo, &["add", "a.txt"]);
        // Git rereads an entry with matching stat data only when it is not
        // older than the index file, so the copy must keep this mtime.
        set_mtime(&repo.join(".git/index"));
        // Rewritten in place: same inode, size and mtime as the staged file.
        std::fs::write(&file, "two\n").unwrap();
        set_mtime(&file);

        let snap = snapshot(&repo, Some(&head)).unwrap();
        assert_eq!(
            git(&repo, ["show", &format!("{snap}:a.txt")]).unwrap(),
            "two\n"
        );
        assert_eq!(git(&repo, ["show", ":a.txt"]).unwrap(), "one\n");
    }

    #[test]
    fn a_file_staged_and_then_ignored_stays_in_the_snapshot() {
        let (_dir, repo) = repo();
        std::fs::write(repo.join("staged.txt"), "s\n").unwrap();
        run(&repo, &["add", "staged.txt"]);
        std::fs::write(repo.join(".gitignore"), "ignored\nstaged.txt\n").unwrap();
        let head = inspect(&repo).unwrap().head.unwrap();
        let snap = snapshot(&repo, Some(&head)).unwrap();
        let files = git(&repo, ["ls-tree", "--name-only", &snap]).unwrap();
        assert!(files.contains("staged.txt"), "{files}");
    }

    #[test]
    fn snapshot_refs_are_valid_for_any_workspace_name() {
        let (_dir, repo) = repo();
        let head = inspect(&repo).unwrap().head.unwrap();
        for workspace in ["my project", "a..b", "x.lock", ".hidden", "100%"] {
            let name = snapshot_ref(workspace, "TASK-X");
            pin(&repo, &name, &head).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        assert_ne!(snapshot_ref("a b", "T"), snapshot_ref("a%20b", "T"));
    }

    #[test]
    fn snapshot_works_on_an_unborn_branch() {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q"]);
        std::fs::write(dir.path().join("f"), "x").unwrap();
        assert!(inspect(dir.path()).unwrap().head.is_none());
        snapshot(dir.path(), None).unwrap();
    }

    #[test]
    fn a_task_worktree_starts_from_the_exact_commit_and_a_retry_reuses_it() {
        let (dir, repo) = repo();
        let base = inspect(&repo).unwrap().head.unwrap();
        // The branch moves after the preview; the worktree still starts
        // from the commit the person saw.
        std::fs::write(repo.join("a.txt"), "moved\n").unwrap();
        run(&repo, &["commit", "-qam", "moved"]);
        let root = dir.path().join("wt/task-x");
        let made = ensure_worktree(&repo, &root, "task/task-x", &base, "app", "TASK-X").unwrap();
        assert!(made.created);
        assert_eq!(git(&root, ["rev-parse", "HEAD"]).unwrap().trim(), base);
        let again =
            ensure_worktree(&repo, &made.root, "task/task-x", &base, "app", "TASK-X").unwrap();
        assert!(!again.created);
        // Another task's branch name, or a foreign folder, refuses.
        assert!(ensure_worktree(
            &repo,
            &dir.path().join("wt/other"),
            "task/task-x",
            &base,
            "app",
            "TASK-Y"
        )
        .is_err());
        let foreign = dir.path().join("foreign");
        std::fs::create_dir(&foreign).unwrap();
        assert!(ensure_worktree(&repo, &foreign, "task/z", &base, "app", "TASK-Z").is_err());
    }
}
