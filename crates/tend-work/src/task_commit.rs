//! "Commit them as <task title>" in Create PR (C5-D): the task's uncommitted
//! changes, committed on the task's branch without the person going to a
//! shell.
//!
//! Only the task's own changes: a path is committed when it differs now
//! from the task's `start_snapshot` and was not already changed when the
//! task started (in "Use this checkout" the folder can hold the person's own
//! edits; those stay, as Source Changes leaves them out). The plan is a
//! tree, built through a scratch index from `HEAD` plus those paths' content
//! now; the preview names it, and the commit writes exactly that tree, so
//! what is committed is what was shown. The working tree is never touched,
//! and nothing else the person staged moves.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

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
    let mut files = Vec::new();
    let mut left_out = Vec::new();
    for (status, path) in uncommitted {
        if before_start.contains(&path) {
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

/// Record `plan` as a commit on `branch` in `checkout`, only while the
/// branch is still at the plan's parent. The real index then takes the
/// committed paths' new state; the working tree is not touched. Returns
/// the commit.
///
/// # Errors
/// The branch moved, Git has no author identity, or Git fails.
pub fn commit(checkout: &WorkCheckout, branch: &str, plan: &CommitPlan) -> Result<String> {
    if plan.files.is_empty() || plan.tree.is_empty() {
        bail!("Nothing of the task's is left to commit.");
    }
    let root = git::toplevel(Path::new(&checkout.path))
        .context("the task's folder is not a Git checkout")?;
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
    // The index follows the committed paths only, so they do not read as
    // staged reversals; whatever else the person staged stays staged.
    for chunk in plan.files.chunks(200) {
        let mut args: Vec<std::ffi::OsString> = vec!["reset".into(), "-q".into(), "--".into()];
        args.extend(
            chunk
                .iter()
                .map(|file| OsStr::new(&format!(":(literal){}", file.path)).to_owned()),
        );
        git::git(&root, &args).context(
            "Committed, but Git's index was not refreshed for the committed files; `git status` shows them as staged",
        )?;
    }
    Ok(made)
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

    /// A checkout task on `main` whose person had `mine.txt` edited at start.
    fn started() -> (tempfile::TempDir, PathBuf, WorkCheckout) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("app");
        std::fs::create_dir(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        run(&repo, &["config", "user.name", "t"]);
        run(&repo, &["config", "user.email", "t@t"]);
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
        let made = commit(&checkout, "main", &plan).unwrap();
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
        assert!(commit(&checkout, "main", &again).is_err());
        assert_eq!(run(&repo, &["rev-parse", "HEAD"]), moved);
    }

    fn plan_again(checkout: &WorkCheckout, repo: &Path) -> CommitPlan {
        let head = run(repo, &["rev-parse", "HEAD"]);
        plan(checkout, &head, "again").unwrap().unwrap()
    }

    #[test]
    fn only_the_persons_edits_left_is_nothing_to_commit() {
        let (_dir, repo, checkout) = started();
        let head = run(&repo, &["rev-parse", "HEAD"]);
        let plan = plan(&checkout, &head, "t").unwrap().unwrap();
        assert!(plan.files.is_empty());
        assert_eq!(plan.left_out.len(), 1);
        assert!(commit(&checkout, "main", &plan).is_err());
        // Without a start snapshot there is no plan.
        let bare = WorkCheckout {
            start_snapshot: None,
            ..checkout
        };
        assert!(super::plan(&bare, &head, "t").unwrap().is_none());
    }
}
