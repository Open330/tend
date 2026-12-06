//! Immutable task-result evidence. Only the owning host opens the checkout.
//! Review lists carry the acceptance receipt. Patch bytes and omitted names
//! stay in the private review database, behind the evidence read's scope.

use std::ffi::OsStr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{checkout_root, full_oid, git, git_env, private_paths, render, DiffStatus, Reason};
use crate::work::WorkCheckout;

mod tree_merge;
use tree_merge::transplant;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// The filed fork point used to verify the same delta after rebasing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<String>,
    /// Present only after explicit confirmation. Create PR records the fallback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<String>,
    pub generation: u64,
    /// Binds the immutable checkout contract, including the repository and task root.
    pub checkout_digest: String,
}

impl AcceptedPatch {
    #[must_use]
    pub fn permits_preview(&self, checkout: &WorkCheckout) -> bool {
        self.incomplete.is_some()
            && self.digest.is_none()
            && self.checkout_digest == checkout_digest(checkout)
    }
}

pub(crate) struct FiledPatch {
    pub evidence: DiffStatus,
    pub omissions: Vec<String>,
    pub checkout_digest: String,
}

static CAPTURES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
const PATH_BYTES: usize = 4 * 1024 * 1024;
type Env<'a> = &'a [(&'a str, &'a OsStr)];

fn checkout_digest(checkout: &WorkCheckout) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(checkout).expect("serializable checkout"))
    )
}

pub(crate) async fn capture(checkout: &WorkCheckout) -> FiledPatch {
    capture_with_deadline(checkout, super::GIT_TIMEOUT).await
}

async fn capture_with_deadline(
    checkout: &WorkCheckout,
    deadline: std::time::Duration,
) -> FiledPatch {
    let mut omissions = Vec::new();
    let result = tokio::time::timeout(deadline, async {
        let _permit = CAPTURES.acquire().await.map_err(|_| Reason::Busy)?;
        snapshot(checkout, &mut omissions).await
    })
    .await
    .unwrap_or(Err(Reason::TimedOut));
    let evidence = result.unwrap_or_else(|reason| DiffStatus::Unavailable {
        reason,
        message: reason.evidence_message(Some(omissions.len()), None),
        private_paths_omitted: Some(omissions.len()),
        changed_private_paths: None,
    });
    FiledPatch {
        evidence,
        omissions,
        checkout_digest: checkout_digest(checkout),
    }
}

async fn bytes(root: &Path, args: &[&str], env: Env<'_>) -> Result<Vec<u8>, Reason> {
    let (bytes, truncated) = git_env(root, args, PATH_BYTES, Reason::SnapshotFailed, env).await?;
    if truncated {
        return Err(Reason::TooLarge);
    }
    Ok(bytes)
}

async fn line(root: &Path, args: &[&str], env: Env<'_>) -> Result<String, Reason> {
    let out = bytes(root, args, env).await?;
    let value = String::from_utf8(out).map_err(|_| Reason::SnapshotFailed)?;
    Ok(value.trim_end_matches('\n').to_owned())
}

async fn oid(root: &Path, revision: &str) -> Result<String, Reason> {
    let value = line(
        root,
        &["rev-parse", "--verify", "--end-of-options", revision],
        &[],
    )
    .await?;
    full_oid(&value)
        .then_some(value)
        .ok_or(Reason::RevisionMissing)
}

// Use the PR's fork point after a rebase. The original committed start must
// still be in that lineage; a rewritten or unrelated baseline needs a new task.
async fn baseline(root: &Path, checkout: &WorkCheckout, head: &str) -> Result<String, Reason> {
    let start = checkout
        .base_commit
        .as_deref()
        .filter(|s| full_oid(s))
        .ok_or(Reason::NoBaseCommit)?;
    if let Some(branch) = &checkout.branch {
        if line(root, &["symbolic-ref", "--quiet", "HEAD"], &[]).await?
            != format!("refs/heads/{branch}")
        {
            return Err(Reason::NotFromTask);
        }
    }
    let mut base = start.to_owned();
    if let Some(target) = checkout
        .base
        .as_deref()
        .filter(|b| Some(*b) != checkout.branch.as_deref() && !full_oid(b))
    {
        let target = oid(root, &format!("refs/heads/{target}^{{commit}}")).await?;
        base = line(root, &["merge-base", &target, head], &[]).await?;
    }
    for (from, to) in [(start, base.as_str()), (base.as_str(), head)] {
        git(
            root,
            &["merge-base", "--is-ancestor", from, to],
            0,
            Reason::NotFromTask,
        )
        .await?;
    }
    Ok(base)
}

/// A canonical tree delta. Full old/new blob IDs, file modes and
/// NUL-delimited paths bind binary, mode-only and deletion changes equally.
async fn digest(root: &Path, base: &str, tree: &str, env: Env<'_>) -> Result<String, Reason> {
    let args = [
        "diff-tree",
        "-r",
        "--no-commit-id",
        "--raw",
        "-z",
        "--no-abbrev",
        "--no-renames",
        "--no-relative",
        "--ignore-submodules=none",
        base,
        tree,
        "--",
    ];
    Ok(format!(
        "{:x}",
        Sha256::digest(bytes(root, &args, env).await?)
    ))
}

// tempfile's default directory mode follows the caller's umask. Git writes
// objects there (including omitted paths during comparison), so set the mode
// at creation before the first file is opened.
fn private_tempdir() -> Result<tempfile::TempDir, Reason> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("tend-patch-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir().map_err(|_| Reason::SnapshotFailed)
}

async fn object_store(root: &Path, head: &str) -> Result<tempfile::TempDir, Reason> {
    let temp = private_tempdir()?;
    if tokio::fs::canonicalize(temp.path())
        .await
        .map_err(|_| Reason::SnapshotFailed)?
        .starts_with(root)
    {
        return Err(Reason::SnapshotFailed);
    }
    let format = if head.len() == 64 {
        "--object-format=sha256"
    } else {
        "--object-format=sha1"
    };
    bytes(temp.path(), &["init", "--bare", "--template=", format], &[]).await?;
    let objects = line(
        root,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
        &[],
    )
    .await?;
    if objects.contains(['\r', '\n']) {
        return Err(Reason::NotGit);
    }
    tokio::fs::write(
        temp.path().join("objects/info/alternates"),
        format!("{objects}\n"),
    )
    .await
    .map_err(|_| Reason::SnapshotFailed)?;
    Ok(temp)
}

async fn snapshot(
    checkout: &WorkCheckout,
    omissions: &mut Vec<String>,
) -> Result<DiffStatus, Reason> {
    let root = checkout_root(checkout).await?;
    let head = oid(&root, "HEAD^{commit}").await?;
    let base = baseline(&root, checkout, &head).await?;
    let start = checkout
        .start_snapshot
        .as_deref()
        .filter(|s| full_oid(s))
        .ok_or(Reason::NoStartSnapshot)?;
    let committed = checkout
        .base_commit
        .as_deref()
        .ok_or(Reason::NoBaseCommit)?;
    // Verify the start object even when it equals the committed baseline.
    if oid(&root, &format!("{start}^{{commit}}")).await? != start {
        return Err(Reason::RevisionMissing);
    }
    let excludes = private_paths(&root, committed, start).await?;
    *omissions = excludes
        .iter()
        .filter_map(|s| s.strip_prefix(":(exclude,literal)").map(str::to_owned))
        .collect();

    // Use a private object store as well as a private index. No repository
    // clean filter, hook, or fsmonitor runs, and no review objects are left
    // in the person's repository. The real index determines file membership.
    let temp = object_store(&root, &head).await?;
    let env: Env<'_> = &[
        ("GIT_DIR", temp.path().as_os_str()),
        ("GIT_WORK_TREE", root.as_os_str()),
    ];
    bytes(&root, &["read-tree", &head], env).await?;
    bytes(&root, &["add", "-u", "--"], env).await?;
    stage_new(&root, &head, env, temp.path()).await?;
    let tree = line(&root, &["write-tree"], env).await?;
    let projected = match strip_private(&root, temp.path(), env, committed, start, &tree).await {
        Ok(projected) => projected,
        Err(reason @ Reason::DirtyPathsChanged) => {
            let overlap = changed_private_paths(&root, start, &tree, omissions, env).await?;
            return Ok(DiffStatus::Unavailable {
                reason,
                message: reason.evidence_message(Some(omissions.len()), Some(overlap)),
                private_paths_omitted: Some(omissions.len()),
                changed_private_paths: Some(overlap),
            });
        }
        Err(reason) => return Err(reason),
    };
    let hash = digest(&root, &base, &projected, env).await?;
    let mut evidence = render(checkout, &root, base.clone(), projected.clone(), &[], env).await?;
    if let DiffStatus::Available {
        patch_digest,
        files,
        truncated,
        files_omitted,
        private_paths_omitted,
        ..
    } = &mut evidence
    {
        if *truncated || *files_omitted > 0 {
            return Err(Reason::TooLarge);
        }
        // A clean filter can replace a working file's contents (e.g. LFS).
        // Do not publish its unfiltered bytes as a Git patch.
        let mut args = vec!["check-attr", "-z", "filter", "--"];
        for file in files {
            args.push(&file.path);
            if let Some(old) = &file.old_path {
                args.push(old);
            }
        }
        if args.len() > 4 {
            let attrs = bytes(&root, &args, &[]).await?;
            if attrs
                .split(|b| *b == 0)
                .skip(2)
                .step_by(3)
                .any(|v| !matches!(v, b"unspecified" | b"unset"))
            {
                return Err(Reason::SnapshotFailed);
            }
        }
        let surfaced = changed_private_paths(&root, &base, &projected, omissions, env).await?;
        *private_paths_omitted = omissions.len().saturating_sub(surfaced);
        *patch_digest = Some(hash);
    }
    if oid(&root, "HEAD^{commit}").await? != head {
        return Err(Reason::NotFromTask);
    }
    Ok(evidence)
}

// Subtract the start snapshot's private delta. Replay it as a round-trip
// check: Git's trivial merge can otherwise discard overlapping changes when
// both sides remove the same path or produce the same entry.
async fn strip_private(
    root: &Path,
    scratch: &Path,
    env: Env<'_>,
    committed: &str,
    start: &str,
    now: &str,
) -> Result<String, Reason> {
    if start == committed {
        return Ok(now.to_owned());
    }
    let projected = transplant(root, scratch, env, start, now, committed).await?;
    let replay = transplant(root, scratch, env, committed, &projected, start).await?;
    if replay != now {
        return Err(Reason::DirtyPathsChanged);
    }
    Ok(projected)
}

/// Build the task-only version of an existing working-tree snapshot for
/// the commit preview. The caller must verify the returned tree against
/// the accepted patch before offering to commit it.
///
/// # Errors
/// The snapshot is unavailable or its private and task changes overlap.
pub async fn project_commit(checkout: &WorkCheckout, snapshot: &str) -> Result<String, String> {
    let project = async {
        let root = checkout_root(checkout).await?;
        let start = checkout
            .start_snapshot
            .as_deref()
            .filter(|oid| full_oid(oid))
            .ok_or(Reason::NoStartSnapshot)?;
        let committed = checkout
            .base_commit
            .as_deref()
            .filter(|oid| full_oid(oid))
            .ok_or(Reason::NoBaseCommit)?;
        let now = oid(&root, &format!("{snapshot}^{{tree}}")).await?;
        let scratch = private_tempdir()?;
        strip_private(&root, scratch.path(), &[], committed, start, &now).await
    };
    tokio::time::timeout(super::GIT_TIMEOUT, project)
        .await
        .unwrap_or(Err(Reason::TimedOut))
        .map_err(|reason| reason.evidence_message(None, None))
}

/// Both trees are immutable here. Query only path names; the protected
/// baseline and later edits to it must never appear in the stored diff.
async fn changed_private_paths(
    root: &Path,
    start: &str,
    tree: &str,
    omissions: &[String],
    env: Env<'_>,
) -> Result<usize, Reason> {
    if omissions.is_empty() {
        return Ok(0);
    }
    let mut args = vec![
        "--literal-pathspecs",
        "diff-tree",
        "-r",
        "--no-commit-id",
        "--name-only",
        "--no-renames",
        "-z",
        start,
        tree,
        "--",
    ];
    args.extend(omissions.iter().map(String::as_str));
    let names = bytes(root, &args, env).await?;
    let paths = std::str::from_utf8(&names).map_err(|_| Reason::PrivateBaselineUnavailable)?;
    let private: std::collections::HashSet<_> = omissions.iter().map(Path::new).collect();
    let changed: std::collections::HashSet<_> = paths
        .split_terminator('\0')
        .filter_map(|name| Path::new(name).ancestors().find(|p| private.contains(p)))
        .collect();
    Ok(changed.len())
}

async fn stage_new(root: &Path, head: &str, env: Env<'_>, temp: &Path) -> Result<(), Reason> {
    let mut names = bytes(
        root,
        &["ls-files", "--others", "--exclude-standard", "-z", "--"],
        &[],
    )
    .await?;
    names.extend(
        bytes(
            root,
            &[
                "diff",
                "--cached",
                "--diff-filter=A",
                "--no-renames",
                "--name-only",
                "-z",
                head,
                "--",
            ],
            &[],
        )
        .await?,
    );
    let mut add = Vec::new();
    for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let path = std::str::from_utf8(name).map_err(|_| Reason::SnapshotFailed)?;
        match tokio::fs::symlink_metadata(root.join(path)).await {
            Ok(m) if m.is_file() || m.is_symlink() => {
                add.extend(name);
                add.push(0);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(Reason::SnapshotFailed),
        }
    }
    if !add.is_empty() {
        let paths = temp.join("new-paths");
        tokio::fs::write(&paths, add)
            .await
            .map_err(|_| Reason::SnapshotFailed)?;
        let arg = format!(
            "--pathspec-from-file={}",
            paths.to_str().ok_or(Reason::SnapshotFailed)?
        );
        bytes(
            root,
            &[
                "--literal-pathspecs",
                "add",
                "--force",
                &arg,
                "--pathspec-file-nul",
            ],
            env,
        )
        .await?;
    }
    Ok(())
}

/// Verify a proposed commit tree or an immutable commit against the accepted
/// result. Every committed path participates, including any private path the
/// result left out.
///
/// # Errors
/// The checkout, base or complete tree delta differs from the accepted one.
pub async fn verify(
    checkout: &WorkCheckout,
    head: &str,
    tree: &str,
    accepted: &AcceptedPatch,
) -> Result<(), String> {
    let matches = async {
        if !full_oid(head)
            || !full_oid(tree)
            || checkout_digest(checkout) != accepted.checkout_digest
        {
            return Err(Reason::SourceMismatch);
        }
        let root = checkout_root(checkout).await?;
        let base = baseline(&root, checkout, head).await?;
        let tree = oid(&root, &format!("{tree}^{{tree}}")).await?;
        if let Some(filed_base) = &accepted.base_revision {
            if !full_oid(filed_base) {
                return Err(Reason::RevisionMissing);
            }
            if filed_base != &base {
                let temp = object_store(&root, head).await?;
                let env = &[
                    ("GIT_DIR", temp.path().as_os_str()),
                    ("GIT_WORK_TREE", root.as_os_str()),
                ];
                let original =
                    transplant(&root, temp.path(), env, &base, filed_base, &tree).await?;
                let replay =
                    transplant(&root, temp.path(), env, filed_base, &base, &original).await?;
                return Ok(replay == tree
                    && Some(digest(&root, filed_base, &original, env).await?) == accepted.digest);
            }
        }
        Ok(Some(digest(&root, &base, &tree, &[]).await?) == accepted.digest)
    };
    match tokio::time::timeout(super::GIT_TIMEOUT, matches).await {
        Ok(Ok(true)) => Ok(()),
        _ => Err("The committed changes differ from the accepted task patch. Restore the accepted changes or file a new result for review.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::work_store::WorkStore;
    use crate::review::{
        ActorKind, DispositionKind, NewReview, ReviewAction, ReviewActor, ReviewStore, ReviewTarget,
    };
    use crate::work::{WorkEdit, WorkIdentity};
    use std::fs;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    struct Fixture {
        dir: tempfile::TempDir,
        checkout: WorkCheckout,
        works: crate::dashboard::work_store::SharedWorkStore,
        reviews: ReviewStore,
        new: NewReview,
    }

    impl Fixture {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().join("app");
            fs::create_dir(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main", "--template="]);
            fs::write(repo.join("private"), "original\ntask old\nupstream old\n").unwrap();
            git(&repo, &["add", "private"]);
            git(&repo, &["commit", "-qm", "base"]);
            let base = git(&repo, &["rev-parse", "HEAD"]);
            git(&repo, &["switch", "-qc", "task/test"]);
            fs::write(
                repo.join("private"),
                "secret dirty start\ntask old\nupstream old\n",
            )
            .unwrap();
            git(&repo, &["add", "private"]);
            let tree = git(&repo, &["write-tree"]);
            let start = git(
                &repo,
                &["commit-tree", &tree, "-p", &base, "-m", "dirty start"],
            );
            let path = repo.to_str().unwrap().to_owned();
            let checkout = WorkCheckout {
                selected: path.clone(),
                path: path.clone(),
                source: Some(path),
                branch: Some("task/test".into()),
                base: Some("main".into()),
                base_commit: Some(base),
                start_snapshot: Some(start),
                ..WorkCheckout::default()
            };
            let identity = WorkIdentity::new("w", "task");
            let mut store = WorkStore::memory();
            store
                .edit_as(
                    identity.clone(),
                    WorkEdit {
                        checkout: Some(checkout.clone()),
                        ..WorkEdit::default()
                    },
                    Some(&crate::work_verify::Declarer::Operator),
                )
                .await
                .unwrap();
            let works = Arc::new(Mutex::new(store));
            let reviews = ReviewStore::open(&dir.path().join("db/reviews.sqlite"))
                .unwrap()
                .with_work_store(works.clone());
            let new = NewReview {
                target: ReviewTarget::Work {
                    workspace: identity.workspace_id,
                    work: identity.work_id,
                    alias: None,
                    pipeline_generation: None,
                },
                summary: "Done".into(),
                requested_by: actor(),
                anchor: None,
                decision: None,
                idempotency_key: Some("one".into()),
            };
            Self {
                dir,
                checkout,
                works,
                reviews,
                new,
            }
        }

        fn path(&self) -> &Path {
            Path::new(&self.checkout.path)
        }
    }

    fn actor() -> ReviewActor {
        ReviewActor {
            kind: ActorKind::User,
            label: None,
        }
    }

    #[tokio::test]
    async fn filed_patch_survives_restart_and_rebase_and_binds_only_its_own_repository() {
        let a = Fixture::new().await;
        let b = Fixture::new().await;
        for f in [&a, &b] {
            fs::write(f.path().join("result"), "filed\n").unwrap();
        }
        let item = a.reviews.create(a.new.clone()).await.unwrap();
        let b_item = b.reviews.create(b.new.clone()).await.unwrap();
        fs::write(a.path().join("result"), "later\n").unwrap();
        assert_eq!(item.id, a.reviews.create(a.new.clone()).await.unwrap().id);
        let reopened = ReviewStore::open(&a.dir.path().join("db/reviews.sqlite")).unwrap();
        let DiffStatus::Available {
            diff,
            private_paths_omitted,
            patch_digest,
            ..
        } = super::super::read(&reopened, &a.works, &item.id)
            .await
            .unwrap()
        else {
            panic!("missing filed evidence: {:?}", item.patch_incomplete)
        };
        assert!(diff.contains("+filed") && !diff.contains("later") && !diff.contains("private"));
        assert_eq!(private_paths_omitted, 1);
        let accepted = reopened
            .dispose(item.id, DispositionKind::Accepted, actor(), None)
            .await
            .unwrap()
            .disposition
            .unwrap()
            .accepted_patch
            .unwrap();
        assert_eq!(accepted.digest, patch_digest);
        assert_eq!(accepted.generation, item.generation);
        let head = git(a.path(), &["rev-parse", "HEAD"]);
        assert!(verify(&a.checkout, &head, &head, &accepted).await.is_err());
        // Commit the accepted change alone, then rebase onto an upstream change.
        git(a.path(), &["restore", "--staged", "--worktree", "private"]);
        fs::write(a.path().join("result"), "filed\n").unwrap();
        git(a.path(), &["add", "result"]);
        git(a.path(), &["commit", "-qm", "task"]);
        git(a.path(), &["switch", "-q", "main"]);
        fs::write(a.path().join("upstream"), "new base\n").unwrap();
        git(a.path(), &["add", "upstream"]);
        git(a.path(), &["commit", "-qm", "upstream"]);
        git(a.path(), &["rebase", "main", "task/test"]);
        let head = git(a.path(), &["rev-parse", "HEAD"]);
        verify(&a.checkout, &head, &head, &accepted).await.unwrap();
        git(b.path(), &["restore", "--staged", "--worktree", "private"]);
        git(b.path(), &["add", "result"]);
        git(b.path(), &["commit", "-qm", "same patch"]);
        let other = git(b.path(), &["rev-parse", "HEAD"]);
        let own = b
            .reviews
            .dispose(b_item.id, DispositionKind::Accepted, actor(), None)
            .await
            .unwrap()
            .disposition
            .unwrap()
            .accepted_patch
            .unwrap();
        verify(&b.checkout, &other, &other, &own).await.unwrap();
        assert!(verify(&b.checkout, &other, &other, &accepted)
            .await
            .is_err());
        // Nor can a committed private or unrelated change ride with the reviewed one.
        fs::write(a.path().join("private"), "unreviewed\n").unwrap();
        git(a.path(), &["commit", "-qam", "extra"]);
        let extra = git(a.path(), &["rev-parse", "HEAD"]);
        assert!(verify(&a.checkout, &extra, &extra, &accepted)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn adjacent_task_hunk_is_private_safe_and_survives_a_same_file_rebase() {
        let f = Fixture::new().await;
        let path = f.path();
        let file = path.join("private");
        fs::write(&file, "secret dirty start\ntask new\nupstream old\n").unwrap();
        let item = f.reviews.create(f.new.clone()).await.unwrap();
        let DiffStatus::Available {
            diff,
            private_paths_omitted,
            patch_digest,
            ..
        } = super::super::read(&f.reviews, &f.works, &item.id)
            .await
            .unwrap()
        else {
            panic!("patch incomplete: {:?}", item.patch_incomplete);
        };
        assert!(diff.contains("-task old\n+task new\n"), "{diff}");
        assert!(!diff.contains("secret dirty start"), "{diff}");
        assert_eq!(private_paths_omitted, 0);
        let accepted = f
            .reviews
            .dispose(item.id, DispositionKind::Accepted, actor(), None)
            .await
            .unwrap()
            .disposition
            .unwrap()
            .accepted_patch
            .unwrap();
        assert_eq!(accepted.digest, patch_digest);

        // Build the rebased trees explicitly so Git's context matching does
        // not decide whether the adjacent non-overlapping edits are allowed.
        git(path, &["restore", "--staged", "--worktree", "private"]);
        git(path, &["switch", "-q", "main"]);
        fs::write(&file, "original\ntask old\nupstream new\n").unwrap();
        git(path, &["commit", "-qam", "upstream"]);
        git(path, &["switch", "-q", "task/test"]);
        git(path, &["reset", "--hard", "main"]);
        fs::write(&file, "original\ntask new\nupstream new\n").unwrap();
        git(path, &["commit", "-qam", "rebased task"]);
        let head = git(path, &["rev-parse", "HEAD"]);
        verify(&f.checkout, &head, &head, &accepted).await.unwrap();

        fs::write(&file, "original\ntask new\nupstream old\n").unwrap();
        git(path, &["commit", "-qam", "unreviewed upstream revert"]);
        let head = git(path, &["rev-parse", "HEAD"]);
        assert!(verify(&f.checkout, &head, &head, &accepted).await.is_err());
    }

    #[tokio::test]
    async fn overlap_with_private_content_requires_explicit_acceptance() {
        let f = Fixture::new().await;
        fs::write(
            f.path().join("private"),
            "changed the private line\ntask old\nupstream old\n",
        )
        .unwrap();
        let item = f.reviews.create(f.new.clone()).await.unwrap();
        assert!(matches!(
            super::super::read(&f.reviews, &f.works, &item.id)
                .await
                .unwrap(),
            DiffStatus::Unavailable {
                reason: Reason::DirtyPathsChanged,
                changed_private_paths: Some(1),
                ..
            }
        ));
        assert!(f
            .reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, actor(), None)
            .await
            .is_err());
        let (explicit, _) = f
            .reviews
            .dispose_exact(
                item.id,
                ReviewAction::AcceptWithoutCompletePatch,
                actor(),
                None,
            )
            .await
            .unwrap();
        assert!(explicit
            .disposition
            .unwrap()
            .accepted_patch
            .unwrap()
            .permits_preview(&f.checkout));
    }

    #[tokio::test]
    async fn time_and_size_limits_require_explicit_confirmation_and_record_the_exception() {
        let f = Fixture::new().await;
        let expired = capture_with_deadline(&f.checkout, std::time::Duration::ZERO).await;
        assert!(matches!(
            expired.evidence,
            DiffStatus::Unavailable {
                reason: Reason::TimedOut,
                ..
            }
        ));
        fs::write(
            f.path().join("large"),
            "overflow\n".repeat(super::super::PATCH_BYTES / 4),
        )
        .unwrap();
        let item = f.reviews.create(f.new.clone()).await.unwrap();
        assert!(item.patch_incomplete.as_deref().unwrap().contains("96 KiB"));
        assert!(f
            .reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, actor(), None)
            .await
            .is_err());
        let (decision, replay) = f
            .reviews
            .dispose_exact(
                item.id,
                ReviewAction::AcceptWithoutCompletePatch,
                actor(),
                None,
            )
            .await
            .unwrap();
        assert!(!replay);
        let receipt = decision.disposition.unwrap().accepted_patch.unwrap();
        assert!(receipt.digest.is_none() && receipt.permits_preview(&f.checkout));
        assert_eq!(receipt.generation, item.generation);
    }
}
