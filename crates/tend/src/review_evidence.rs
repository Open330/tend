//! Read the tree comparison attached to one review, on the host that holds it.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::dashboard::work_store::SharedWorkStore;
use crate::decision::Evidence;
use crate::fleet::{FleetHostState, FleetOperation, FleetRuntime, HostAccessMode};
use crate::review::{ReviewError, ReviewStore, ReviewTarget};
use crate::work::WorkCheckout;

pub const CAPABILITY: &str = "review_evidence_diff_v1";
const PATCH_BYTES: usize = 96 * 1024;
const METADATA_BYTES: usize = 512 * 1024;
const FILE_LIMIT: usize = 200;
const GIT_TIMEOUT: Duration = Duration::from_secs(4);
static GIT_READS: Semaphore = Semaphore::const_new(2);

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ReviewEvidenceDiff {
    pub review_id: String,
    pub host: String,
    #[serde(flatten)]
    pub evidence: DiffStatus,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DiffStatus {
    Available {
        base_revision: String,
        revision: String,
        summary: DiffSummary,
        files: Vec<DiffFile>,
        files_omitted: usize,
        diff: String,
        truncated: bool,
    },
    Unavailable {
        reason: Reason,
        message: String,
    },
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct DiffSummary {
    pub files: usize,
    pub added: u64,
    pub deleted: u64,
    pub binary: usize,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DiffFile {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: char,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    ReviewNotFound,
    StoreUnavailable,
    NoCheckoutRecord,
    NoStartSnapshot,
    NoRevision,
    CheckoutMissing,
    RevisionMissing,
    NotGit,
    TooLarge,
    HostUnreachable,
    Unsupported,
    TimedOut,
    Busy,
    DiffFailed,
}

impl Reason {
    fn message(self) -> &'static str {
        match self {
            Self::ReviewNotFound => "The source host has no review with this ID.",
            Self::StoreUnavailable => "The source host could not read its review store.",
            Self::NoCheckoutRecord => "This review has no recorded task checkout.",
            Self::NoStartSnapshot => "The task has no recorded starting snapshot.",
            Self::NoRevision => "This review does not specify one full Git commit ID.",
            Self::CheckoutMissing => "The recorded checkout is missing or inaccessible.",
            Self::RevisionMissing => "A recorded commit is missing from the checkout.",
            Self::NotGit => "The recorded folder is no longer a Git checkout.",
            Self::TooLarge => "The diff has too much file metadata to summarize.",
            Self::HostUnreachable => "The source host could not be reached.",
            Self::Unsupported => "Upgrade Tend on the source host to open this diff.",
            Self::TimedOut => "The source host timed out while reading the diff.",
            Self::Busy => "The source host is already reading diffs. Try again.",
            Self::DiffFailed => "Git could not generate the diff on the source host.",
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("The source host is observe-only.")]
pub(crate) struct ScopeDenied;

pub(crate) async fn fetch(
    reviews: &ReviewStore,
    work_store: &SharedWorkStore,
    fleet: Option<&FleetRuntime>,
    review_id: String,
    host: Option<&str>,
) -> Result<ReviewEvidenceDiff, ScopeDenied> {
    let hosts = match fleet {
        Some(fleet) => fleet.store.snapshot_selected(None).await.hosts,
        None => Vec::new(),
    };
    let Some(alias) = crate::fleet_decisions::remote_alias(host, &hosts) else {
        let evidence = read(reviews, work_store, &review_id).await;
        return Ok(result(
            review_id,
            crate::fleet_decisions::local_alias(&hosts),
            evidence,
        ));
    };
    let evidence = match hosts.iter().find(|host| !host.local && host.alias == alias) {
        Some(host) if host.mode != HostAccessMode::Control => return Err(ScopeDenied),
        Some(host)
            if matches!(
                host.state,
                FleetHostState::Online | FleetHostState::Degraded
            ) =>
        {
            if !host.capabilities.iter().any(|cap| cap == CAPABILITY) {
                Err(Reason::Unsupported)
            } else {
                let command = FleetOperation::ReviewEvidenceDiff {
                    review_id: review_id.clone(),
                };
                let remote = async {
                    fleet?
                        .execute(alias, command, Duration::from_secs(6))
                        .await
                        .ok()?
                        .review_evidence_diff
                };
                match tokio::time::timeout(Duration::from_secs(6), remote).await {
                    Ok(Some(response)) if response.review_id == review_id => {
                        return Ok(ReviewEvidenceDiff {
                            host: alias.to_owned(),
                            ..*response
                        });
                    }
                    _ => Err(Reason::HostUnreachable),
                }
            }
        }
        _ => Err(Reason::HostUnreachable),
    };
    Ok(result(review_id, alias.to_owned(), evidence))
}

fn result(
    review_id: String,
    host: String,
    evidence: Result<DiffStatus, Reason>,
) -> ReviewEvidenceDiff {
    ReviewEvidenceDiff {
        review_id,
        host,
        evidence: evidence.unwrap_or_else(|reason| DiffStatus::Unavailable {
            reason,
            message: reason.message().into(),
        }),
    }
}

async fn read(
    reviews: &ReviewStore,
    work_store: &SharedWorkStore,
    review_id: &str,
) -> Result<DiffStatus, Reason> {
    let item = reviews
        .get(review_id.to_owned())
        .await
        .map_err(|error| match error {
            ReviewError::NotFound(_) => Reason::ReviewNotFound,
            _ => Reason::StoreUnavailable,
        })?;
    let ReviewTarget::Work {
        workspace, work, ..
    } = item.target
    else {
        return Err(Reason::NoCheckoutRecord);
    };
    let checkout = work_store
        .lock()
        .await
        .get(&crate::work::WorkIdentity::new(workspace, work))
        .and_then(|work| work.plan?.checkout)
        .ok_or(Reason::NoCheckoutRecord)?;
    let base = checkout
        .start_snapshot
        .as_deref()
        .filter(|oid| full_oid(oid))
        .ok_or(Reason::NoStartSnapshot)?
        .to_ascii_lowercase();
    let mut revisions = item
        .decision
        .iter()
        .flat_map(|decision| &decision.evidence)
        .filter_map(|e| match e {
            Evidence::Commit { sha, .. } if full_oid(sha) => Some(sha.to_ascii_lowercase()),
            _ => None,
        });
    let revision = revisions.next().ok_or(Reason::NoRevision)?;
    if revisions.any(|oid| oid != revision) {
        return Err(Reason::NoRevision);
    }
    let _permit = GIT_READS.try_acquire().map_err(|_| Reason::Busy)?;
    tokio::time::timeout(GIT_TIMEOUT, compare(&checkout, base, revision))
        .await
        .map_err(|_| Reason::TimedOut)?
}

fn full_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn compare(
    checkout: &WorkCheckout,
    base_revision: String,
    revision: String,
) -> Result<DiffStatus, Reason> {
    let path = Path::new(&checkout.path);
    if !path.is_absolute() || !tokio::fs::metadata(path).await.is_ok_and(|m| m.is_dir()) {
        return Err(Reason::CheckoutMissing);
    }
    // Worktree mode preserves the selected subdirectory beneath the new
    // checkout root. Pin discovery to that root so a replaced .git entry
    // cannot silently make an enclosing repository the source.
    let source = checkout.source.as_deref().ok_or(Reason::NotGit)?;
    let selected = Path::new(&checkout.selected);
    let prefix = selected.strip_prefix(source).map_err(|_| Reason::NotGit)?;
    let path = path
        .ancestors()
        .nth(prefix.components().count())
        .ok_or(Reason::NotGit)?;
    let actual = tokio::fs::canonicalize(path)
        .await
        .map_err(|_| Reason::CheckoutMissing)?;
    let (toplevel, too_long) = git(
        path,
        &["rev-parse", "--show-toplevel"],
        8192,
        Reason::NotGit,
    )
    .await?;
    let toplevel = std::str::from_utf8(&toplevel).map_err(|_| Reason::NotGit)?;
    let toplevel = toplevel.strip_suffix('\n').unwrap_or(toplevel);
    let declared = tokio::fs::canonicalize(toplevel)
        .await
        .map_err(|_| Reason::NotGit)?;
    if too_long || actual != declared {
        return Err(Reason::NotGit);
    }
    for oid in [&base_revision, &revision] {
        // ^{commit} requires a commit, and the identity check also refuses a
        // tag object or a ref whose name happens to look like a complete OID.
        let object = format!("{oid}^{{commit}}");
        let (resolved, _) = git(
            path,
            &["rev-parse", "--verify", "--end-of-options", &object],
            128,
            Reason::RevisionMissing,
        )
        .await?;
        if !String::from_utf8_lossy(&resolved)
            .trim()
            .eq_ignore_ascii_case(oid)
        {
            return Err(Reason::RevisionMissing);
        }
    }
    let (metadata, too_large) = comparison(
        path,
        &base_revision,
        &revision,
        &["--raw", "--numstat", "-z"],
        METADATA_BYTES,
    )
    .await?;
    if too_large {
        return Err(Reason::TooLarge);
    }
    let (summary, files) = summarize(&metadata).ok_or(Reason::DiffFailed)?;
    let files_omitted = summary.files - files.len();
    let (patch, mut truncated) = comparison(
        path,
        &base_revision,
        &revision,
        &["--patch", "--unified=3"],
        PATCH_BYTES,
    )
    .await?;
    let mut diff = String::from_utf8_lossy(&patch).into_owned();
    if diff.len() > PATCH_BYTES {
        let mut boundary = PATCH_BYTES;
        while !diff.is_char_boundary(boundary) {
            boundary -= 1;
        }
        diff.truncate(boundary);
        truncated = true;
    }
    Ok(DiffStatus::Available {
        base_revision,
        revision,
        summary,
        files,
        files_omitted,
        diff,
        truncated,
    })
}

async fn comparison(
    path: &Path,
    base: &str,
    revision: &str,
    mode: &[&str],
    limit: usize,
) -> Result<(Vec<u8>, bool), Reason> {
    let mut args = vec![
        "diff-tree",
        "-r",
        "--no-commit-id",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--submodule=short",
        "--ignore-submodules=dirty",
        "--find-renames",
        "-l200",
        "--no-relative",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ];
    args.extend_from_slice(mode);
    args.extend_from_slice(&[base, revision, "--"]);
    git(path, &args, limit, Reason::DiffFailed).await
}

async fn git(
    path: &Path,
    args: &[&str],
    limit: usize,
    failure: Reason,
) -> Result<(Vec<u8>, bool), Reason> {
    let mut command = Command::new("git");
    // Ignore repository overrides inherited by the daemon. Git may read
    // local configuration, but the chosen plumbing commands never run hooks,
    // helpers, textconv, or external diff drivers, including on partial clones.
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    let mut child = command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "--no-pager",
            "--no-replace-objects",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.bigFileThreshold=1m",
        ])
        .arg("-C")
        .arg(path)
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| Reason::DiffFailed)?;
    let stdout = child.stdout.take().ok_or(Reason::DiffFailed)?;
    let mut bytes = Vec::new();
    stdout
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Reason::DiffFailed)?;
    if bytes.len() > limit {
        child.kill().await.ok();
        bytes.truncate(limit);
        return Ok((bytes, true));
    }
    if !child.wait().await.is_ok_and(|status| status.success()) {
        return Err(failure);
    }
    Ok((bytes, false))
}

fn summarize(metadata: &[u8]) -> Option<(DiffSummary, Vec<DiffFile>)> {
    let mut records = metadata.split(|b| *b == 0).peekable();
    let mut stats = Vec::new();
    while records
        .peek()
        .is_some_and(|record| record.starts_with(b":"))
    {
        let header = records.next()?;
        let status = match *header.split(|b| *b == b' ').next_back()?.first()? {
            b'A' => 'A',
            b'D' => 'D',
            b'R' => 'R',
            b'M' | b'T' => 'M',
            _ => return None,
        };
        let first_path = records.next()?;
        let (path, old_path) = if status == 'R' {
            (records.next()?, Some(first_path))
        } else {
            (first_path, None)
        };
        stats.push((path, old_path, status));
    }
    let mut summary = DiffSummary::default();
    let mut files = Vec::new();
    for (path, old_path, status) in stats {
        let mut stat = records.next()?.splitn(3, |b| *b == b'\t');
        let added = count(stat.next()?)?;
        let deleted = count(stat.next()?)?;
        let name = stat.next()?;
        if let Some(old_path) = old_path {
            if !name.is_empty() || records.next()? != old_path || records.next()? != path {
                return None;
            }
        } else if name != path {
            return None;
        }
        summary.files += 1;
        summary.added = summary.added.checked_add(added.unwrap_or(0))?;
        summary.deleted = summary.deleted.checked_add(deleted.unwrap_or(0))?;
        summary.binary += usize::from(added.is_none());
        if files.len() < FILE_LIMIT {
            files.push(DiffFile {
                path: String::from_utf8_lossy(path).into_owned(),
                old_path: old_path.map(|path| String::from_utf8_lossy(path).into_owned()),
                status,
                added,
                deleted,
            });
        }
    }
    (records.next()? == b"" && records.next().is_none()).then_some((summary, files))
}

fn count(bytes: &[u8]) -> Option<Option<u64>> {
    if bytes == b"-" {
        Some(None)
    } else {
        Some(Some(std::str::from_utf8(bytes).ok()?.parse().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::work_store::WorkStore;
    use crate::review::{ActorKind, NewReview, ReviewActor};
    use crate::work::{WorkEdit, WorkIdentity};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    fn git_fixture(path: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .arg("-C")
            .arg(path)
            .args([
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=Test",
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
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[tokio::test]
    async fn review_fetch_compares_the_recorded_trees_with_complete_summary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        git_fixture(path, &["init", "--template="]);
        std::fs::write(path.join("old name"), "old content\n").unwrap();
        std::fs::write(path.join("deleted"), "remove\n").unwrap();
        git_fixture(path, &["add", "--all"]);
        git_fixture(path, &["commit", "-m", "start"]);
        let base = git_fixture(path, &["rev-parse", "HEAD"]);
        std::fs::rename(path.join("old name"), path.join("renamed")).unwrap();
        std::fs::remove_file(path.join("deleted")).unwrap();
        std::fs::write(path.join("binary"), [0, 1, 2]).unwrap();
        std::fs::write(path.join("patch"), "result\n".repeat(PATCH_BYTES / 4)).unwrap();
        for number in 0..FILE_LIMIT {
            std::fs::write(path.join(format!("small-{number:04}")), "line\n").unwrap();
        }
        git_fixture(path, &["add", "--all"]);
        git_fixture(path, &["commit", "-m", "result"]);
        let revision = git_fixture(path, &["rev-parse", "HEAD"]);
        std::fs::write(path.join("later"), "unrelated\n").unwrap();
        git_fixture(path, &["add", "--all"]);
        git_fixture(path, &["commit", "-m", "later"]);
        std::fs::write(path.join("patch"), "working tree only\n").unwrap();

        let identity = WorkIdentity::new("test", "WORK-1");
        let mut work_store = WorkStore::memory();
        work_store
            .edit(
                identity.clone(),
                WorkEdit {
                    checkout: Some(WorkCheckout {
                        path: path.to_str().unwrap().into(),
                        selected: path.to_str().unwrap().into(),
                        source: Some(path.to_str().unwrap().into()),
                        start_snapshot: Some(base.clone()),
                        ..WorkCheckout::default()
                    }),
                    ..WorkEdit::default()
                },
            )
            .await
            .unwrap();
        let works = Arc::new(Mutex::new(work_store));
        let reviews = ReviewStore::in_memory();
        let item = reviews
            .create(NewReview {
                target: ReviewTarget::Work {
                    workspace: identity.workspace_id,
                    work: identity.work_id,
                    alias: None,
                    pipeline_generation: None,
                },
                summary: "Review this result".into(),
                anchor: None,
                idempotency_key: None,
                requested_by: ReviewActor {
                    kind: ActorKind::Agent,
                    label: None,
                },
                decision: Some(crate::decision::Decision {
                    evidence: vec![Evidence::Commit {
                        sha: revision.clone(),
                        repo: Some(path.join("unrelated-checkout").display().to_string()),
                    }],
                    ..crate::decision::Decision::default()
                }),
            })
            .await
            .unwrap();

        let result = fetch(&reviews, &works, None, item.id.clone(), None)
            .await
            .unwrap();
        assert_eq!(result.review_id, item.id);
        let DiffStatus::Available {
            base_revision,
            revision: served,
            summary,
            files,
            files_omitted,
            diff,
            truncated,
        } = result.evidence
        else {
            panic!("{:?}", result.evidence);
        };
        assert_eq!(base_revision, base);
        assert_eq!(served, revision);
        assert_eq!(summary.files, FILE_LIMIT + 4);
        assert_eq!(summary.added, (FILE_LIMIT + PATCH_BYTES / 4) as u64);
        assert_eq!(summary.deleted, 1);
        assert_eq!(summary.binary, 1);
        assert_eq!(files.len(), FILE_LIMIT);
        assert_eq!(files_omitted, 4);
        let rename = files.iter().find(|file| file.status == 'R').unwrap();
        assert_eq!(rename.path, "renamed");
        assert_eq!(rename.old_path.as_deref(), Some("old name"));
        assert!(truncated);
        assert!(diff.len() <= PATCH_BYTES);
        assert!(diff.contains("+result"));
        assert!(!diff.contains("working tree only"));
        assert!(!diff.contains("later"));
    }
}
